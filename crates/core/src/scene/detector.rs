//! Автомат детекта сцен с подтверждением по времени — REQ-00004.
//!
//! Ключевое правило (разбор прототипа §4.3): сравнивать с **эталоном
//! последней подтверждённой сцены**, а не с предыдущим кадром — иначе
//! движение курсора даёт лавину ложных смен.
//!
//! Гистерезис по времени: отличие от эталона должно **держаться ≥ 0,5 с**.
//! Если различие пропало раньше — кандидат снимается и сцена не
//! засчитывается (переход короче 0,5 с).
//!
//! Прокрутка документа (разбор §4.6) меняет кадр целиком, но сцена та же:
//! содержимое сдвинуто, а не заменено. Такой кадр опознаётся по совпадению
//! содержимого при вертикальном сдвиге; эталон при этом «догоняет»
//! содержимое, и новая сцена не засчитывается.

use super::morph::{diff_mask, erode_3x3, large_component_area, scene_threshold_px, Mask};
use super::DetectParams;

/// Границы сцены по времени (секунды).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneBoundary {
    /// Порядковый номер сцены, начиная с 1.
    pub index: u32,
    pub t_start: f64,
    pub t_end: f64,
}

/// Кандидат на новую сцену: отличие от эталона уже зафиксировано, но ещё
/// не подтверждено по времени.
#[derive(Debug, Clone, Copy)]
struct Candidate {
    t_start: f64,
}

/// Автомат детекта сцен: принимает кадры по одному, выдаёт границы сцен.
#[derive(Debug)]
pub struct SceneDetector {
    params: DetectParams,
    width: usize,
    height: usize,
    /// Эталон последней подтверждённой сцены (уменьшенный grayscale).
    /// При прокрутке эталон следует за содержимым — сцена продолжается.
    reference: Vec<u8>,
    /// Текущий кадр — нужен, чтобы сменить эталон при подтверждении.
    current: Vec<u8>,
    /// Кандидат, ждущий подтверждения по времени.
    candidate: Option<Candidate>,
    /// Подтверждённые сцены; `t_end` последней проставляется при финализации.
    scenes: Vec<SceneBoundary>,
    /// Кадры, на которых отличие держалось дольше порога — диагностика.
    frames_above_threshold: u64,
    /// Кадры, отброшенные как прокрутка — диагностика.
    scroll_candidates: u64,
    frame_area: usize,
    threshold_px: u64,
    mask: Mask,
    tmp: Mask,
    eroded: Mask,
    labels: Vec<i32>,
    stack: Vec<usize>,
}

impl SceneDetector {
    /// Новый автомат детекта под указанные параметры.
    pub fn new(params: DetectParams) -> Self {
        let width = params.frame_width as usize;
        let height = params.frame_height as usize;
        let frame_area = width * height;
        Self {
            params,
            width,
            height,
            reference: Vec::new(),
            current: Vec::new(),
            candidate: None,
            scenes: Vec::new(),
            frames_above_threshold: 0,
            scroll_candidates: 0,
            frame_area,
            threshold_px: scene_threshold_px(params.scene_threshold, frame_area),
            mask: Mask::new(),
            tmp: Mask::new(),
            eroded: Mask::new(),
            labels: Vec::new(),
            stack: Vec::new(),
        }
    }

    /// Порог площади крупных компонент, при котором кадр считается новой
    /// сценой (в пикселях уменьшенного кадра).
    pub fn threshold_px(&self) -> u64 {
        self.threshold_px
    }

    /// Число кадров, где отличие от эталона превышало порог.
    pub fn frames_above_threshold(&self) -> u64 {
        self.frames_above_threshold
    }

    /// Число кадров, отброшенных как прокрутка.
    pub fn scroll_candidates(&self) -> u64 {
        self.scroll_candidates
    }

    /// Обработать кадр.
    ///
    /// `time` — момент кадра в секундах от начала записи. Возвращает номер
    /// подтверждённой сцены, если кадр закрыл её границу.
    pub fn push_frame(&mut self, time: f64, frame: &[u8]) -> Option<u32> {
        if frame.len() != self.frame_area {
            return None;
        }

        self.current.clear();
        self.current.extend_from_slice(frame);

        if self.reference.is_empty() {
            // Первый кадр — эталон первой сцены.
            self.reference = frame.to_vec();
            self.scenes.push(SceneBoundary {
                index: 1,
                t_start: 0.0,
                t_end: f64::NAN,
            });
            return None;
        }

        let area = self.changed_area(frame);

        if area > self.threshold_px {
            // Прокрутка документа меняет кадр целиком, но это та же сцена:
            // содержимое сдвинуто, а не заменено. Смена слайда такого
            // сдвига не имеет.
            if self.is_scroll(frame) {
                self.scroll_candidates += 1;
                self.reference.clear();
                self.reference.extend_from_slice(&self.current);
                self.candidate = None;
                return None;
            }

            self.frames_above_threshold += 1;
            match self.candidate {
                None => {
                    self.candidate = Some(Candidate { t_start: time });
                }
                Some(c) => {
                    let held = time - c.t_start;
                    if held >= self.params.confirm_seconds - 1e-9 {
                        return Some(self.confirm(c.t_start));
                    }
                }
            }
        } else {
            // Отличие не держится — кандидат снимается: переход короче
            // 0,5 с сценой не является.
            self.candidate = None;
        }

        None
    }

    /// Похоже ли изменение на прокрутку, а не на смену сцены.
    ///
    /// Признак: содержимое кадра совпадает с эталоном при некотором
    /// вертикальном сдвиге — то есть кадр «переехал», а не изменился.
    /// Проверка строгая: нужно одновременно, чтобы разница без сдвига
    /// была значимой, при сдвиге исчезла, а само сдвиговое совпадение
    /// занимало заметную часть кадра. Иначе случайное совпадение
    /// однородных участков скроет настоящую смену сцены.
    fn is_scroll(&mut self, frame: &[u8]) -> bool {
        if !self.params.detect_scroll {
            return false;
        }
        let roi = self.params.camera_roi_pixels(self.width, self.height);
        let m = super::morph::match_scroll(
            frame,
            &self.reference,
            self.params.brightness_threshold,
            self.width,
            self.height,
            roi,
            &self.params.scroll,
        );

        let shift = match m.axis {
            super::morph::ShiftAxis::Vertical => m.dy,
            super::morph::ShiftAxis::Horizontal => m.dx,
        };

        shift.unsigned_abs() as u32 >= self.params.scroll.min_shift as u32
            && m.base_ratio >= self.params.scroll.base_ratio
            && m.best_ratio <= self.params.scroll.match_ratio
            && m.drop() >= self.params.scroll.drop_ratio
            && m.coverage >= self.params.scroll.coverage
            && m.overlap_rows >= self.params.scroll.min_overlap
    }

    /// Зафинализировать: проставить `t_end` последней сцены.
    pub fn finish(&mut self, duration: f64) -> Vec<SceneBoundary> {
        if let Some(last) = self.scenes.last_mut() {
            if last.t_end.is_nan() {
                last.t_end = duration;
            }
        }
        self.scenes.clone()
    }

    /// Подтвердить новую сцену: предыдущая закрывается, новая открывается.
    fn confirm(&mut self, t_start: f64) -> u32 {
        let index = self.scenes.len() as u32 + 1;

        if let Some(prev) = self.scenes.last_mut() {
            prev.t_end = t_start;
        }

        self.scenes.push(SceneBoundary {
            index,
            t_start,
            t_end: f64::NAN,
        });

        // Новый эталон — кадр, на котором изменение подтвердилось: он уже
        // устойчив, в отличие от первого кадра перехода.
        self.reference.clear();
        self.reference.extend_from_slice(&self.current);

        self.candidate = None;

        index
    }

    /// Площадь крупных компонент отличия от эталона.
    fn changed_area(&mut self, frame: &[u8]) -> u64 {
        let roi = self.params.camera_roi_pixels(self.width, self.height);
        let changed = diff_mask(
            frame,
            &self.reference,
            self.params.brightness_threshold,
            self.width,
            self.height,
            roi,
            &mut self.mask,
        );

        // Быстрый выход: ни одна компонента не может превысить порог
        // крупности, если изменённых пикселей меньше порога.
        if changed <= self.params.min_component_px {
            return 0;
        }

        erode_3x3(&self.mask, self.width, self.height, &mut self.tmp, &mut self.eroded);
        large_component_area(
            &self.eroded,
            self.width,
            self.height,
            self.params.min_component_px,
            &mut self.labels,
            &mut self.stack,
        )
    }
}

/// Хеш кадра (FNV-1a, 64 бит) — для отслеживания пересборки слоёв
/// (REQ-00009).
pub fn frame_hash(frame: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in frame {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 480;
    const H: usize = 270;

    /// Однотонный кадр.
    fn flat(value: u8) -> Vec<u8> {
        vec![value; W * H]
    }

    /// Кадр с блоком `size`×`size` в левом верхнем углу.
    fn with_block(value: u8, size: usize) -> Vec<u8> {
        let mut f = flat(value);
        for y in 0..size {
            for x in 0..size {
                f[y * W + x] = value;
            }
        }
        f
    }

    /// Кадр с «курсором» — маленьким блоком 5×5 (после уменьшения кадра).
    fn cursor_frame(pos: usize) -> Vec<u8> {
        let mut f = flat(10);
        for y in 0..5 {
            for x in 0..5 {
                f[(y + pos / W) * W + (x + pos % W)] = 240;
            }
        }
        f
    }

    /// Кадр «прокручиваемого документа»: строки с псевдослучайной яркостью.
    ///
    /// `offset` — на сколько строк содержимое сдвинуто вверх: строка `y`
    /// кадра содержит то, что в опорном кадре было в строке `y + offset`.
    /// Яркость строк не периодична, поэтому сдвиг определяется однозначно.
    fn document_frame(offset: usize) -> Vec<u8> {
        let mut f = vec![0u8; W * H];
        for y in 0..H {
            let src = (y + offset) % H;
            let mut h = src as u64 + 1;
            h = h
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let value = ((h >> 33) % 200 + 30) as u8;
            for x in 0..W {
                f[y * W + x] = value;
            }
        }
        f
    }

    /// Кадр «широкой таблицы», прокрученной по горизонтали.
    ///
    /// `offset` — на сколько колонок содержимое сдвинуто влево: колонка
    /// `x` кадра содержит то, что в опорном кадре было в колонке
    /// `x + offset`.
    fn wide_document_frame(offset: usize) -> Vec<u8> {
        let mut f = vec![0u8; W * H];
        for x in 0..W {
            let src = (x + offset) % W;
            let mut h = src as u64 + 1;
            h = h
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let base = ((h >> 33) % 200) as usize;
            for y in 0..H {
                f[y * W + x] = ((base + (y * 7) % 11) % 200 + 30) as u8;
            }
        }
        f
    }

    fn params() -> DetectParams {
        DetectParams {
            camera_roi: None,
            ..DetectParams::default()
        }
    }

    #[test]
    fn first_frame_opens_first_scene() {
        let mut d = SceneDetector::new(params());
        assert!(d.push_frame(0.0, &flat(10)).is_none());
        let scenes = d.finish(10.0);
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[0].index, 1);
        assert!((scenes[0].t_start - 0.0).abs() < 1e-9);
        assert!((scenes[0].t_end - 10.0).abs() < 1e-9);
    }

    #[test]
    fn cursor_movement_creates_no_scene() {
        let mut d = SceneDetector::new(params());
        d.push_frame(0.0, &flat(10));
        for i in 0..100 {
            let t = i as f64 * 0.0625;
            assert!(d.push_frame(t, &cursor_frame(i * 37)).is_none());
        }
        assert_eq!(d.finish(10.0).len(), 1);
        assert_eq!(d.frames_above_threshold(), 0);
    }

    #[test]
    fn camera_roi_movement_creates_no_scene() {
        // ROI — правый верхний угол 120×120.
        let p = DetectParams {
            camera_roi: Some(super::super::Roi {
                x0: 0.75,
                y0: 0.0,
                x1: 1.0,
                y1: 0.45,
            }),
            ..DetectParams::default()
        };
        let mut d = SceneDetector::new(p);
        let mut base = flat(10);
        for y in 0..120 {
            for x in 360..480 {
                base[y * W + x] = 90;
            }
        }
        d.push_frame(0.0, &base);

        for i in 0..100 {
            let t = i as f64 * 0.0625;
            let mut f = base.clone();
            // «Шевеление камеры» в ROI.
            let off = i % 30;
            for y in off..off + 40 {
                for x in 380..460 {
                    f[y * W + x] = 200;
                }
            }
            assert!(d.push_frame(t, &f).is_none());
        }
        assert_eq!(d.finish(10.0).len(), 1);
    }

    #[test]
    fn slide_change_creates_scene_after_confirmation() {
        let mut d = SceneDetector::new(params());
        d.push_frame(0.0, &flat(10));
        // Кадры до смены.
        for i in 1..20 {
            d.push_frame(i as f64 * 0.0625, &flat(10));
        }
        // Смена слайда: блок 80×80 — это 2 % кадра, выше порога 1,5 %.
        let mut big = flat(10);
        for y in 0..80 {
            for x in 0..80 {
                big[y * W + x] = 240;
            }
        }
        d.push_frame(20.0 * 0.0625, &big);
        let confirmed = d.push_frame(28.0 * 0.0625, &big);
        assert_eq!(confirmed, Some(2));
        let scenes = d.finish(10.0);
        assert_eq!(scenes.len(), 2);
        assert!((scenes[1].t_start - 20.0 * 0.0625).abs() < 1e-6);
        assert!((scenes[0].t_end - scenes[1].t_start).abs() < 1e-9);
    }

    #[test]
    fn transition_shorter_than_confirm_window_is_not_a_scene() {
        let mut d = SceneDetector::new(params());
        d.push_frame(0.0, &flat(10));
        let mut big = flat(10);
        for y in 0..80 {
            for x in 0..80 {
                big[y * W + x] = 240;
            }
        }
        // Вспышка длится 0,3 с (5 кадров при 16 fps) — меньше 0,5 с.
        for i in 1..=5 {
            d.push_frame(i as f64 * 0.0625, &big);
        }
        for i in 6..40 {
            d.push_frame(i as f64 * 0.0625, &flat(10));
        }
        assert_eq!(d.finish(10.0).len(), 1);
    }

    #[test]
    fn scenes_are_ordered_and_do_not_overlap() {
        let mut d = SceneDetector::new(params());
        d.push_frame(0.0, &flat(10));
        let mut big = flat(10);
        for y in 0..80 {
            for x in 0..80 {
                big[y * W + x] = 240;
            }
        }
        let mut other = flat(200);
        for y in 0..80 {
            for x in 0..80 {
                other[y * W + x] = 20;
            }
        }
        d.push_frame(1.0, &big);
        d.push_frame(1.5, &big);
        d.push_frame(2.0, &other);
        d.push_frame(2.5, &other);
        d.push_frame(3.0, &other);
        let scenes = d.finish(10.0);
        assert_eq!(scenes.len(), 3);
        for pair in scenes.windows(2) {
            assert!(pair[0].t_start < pair[0].t_end);
            assert!((pair[0].t_end - pair[1].t_start).abs() < 1e-9);
        }
        assert!(scenes.last().unwrap().t_end <= 10.0);
    }

    #[test]
    fn scroll_does_not_create_scene() {
        let mut d = SceneDetector::new(params());
        d.push_frame(0.0, &document_frame(0));
        // Прокрутка документа: содержимое уезжает вверх, сцена та же.
        for i in 1..60 {
            let t = i as f64 * 0.0625;
            assert!(
                d.push_frame(t, &document_frame(i * 3)).is_none(),
                "кадр {i} не должен давать сцену"
            );
        }
        assert_eq!(d.finish(10.0).len(), 1);
        assert!(d.scroll_candidates() > 0, "прокрутка должна быть опознана");
    }

    #[test]
    fn horizontal_scroll_does_not_create_scene() {
        let mut d = SceneDetector::new(params());
        d.push_frame(0.0, &wide_document_frame(0));
        // Широкая таблица уезжает влево — сцена та же.
        for i in 1..60 {
            let t = i as f64 * 0.0625;
            assert!(
                d.push_frame(t, &wide_document_frame(i * 7)).is_none(),
                "кадр {i} не должен давать сцену"
            );
        }
        assert_eq!(d.finish(10.0).len(), 1);
        assert!(
            d.scroll_candidates() > 0,
            "горизонтальная прокрутка должна быть опознана"
        );
    }

    #[test]
    fn slide_change_is_not_mistaken_for_scroll() {
        // Блок в углу кадра: при вертикальном сдвиге он уходит из
        // перекрытия, и «сдвиг» выглядит идеальным совпадением. Смена
        // слайда не должна этим объясняться.
        let mut d = SceneDetector::new(params());
        d.push_frame(0.0, &flat(10));
        let mut big = flat(10);
        for y in 0..80 {
            for x in 0..80 {
                big[y * W + x] = 240;
            }
        }
        d.push_frame(1.0, &big);
        assert_eq!(d.push_frame(1.5, &big), Some(2));
        assert_eq!(d.scroll_candidates(), 0);
    }

    #[test]
    fn hash_is_stable_and_sensitive() {
        let a = flat(10);
        let mut b = flat(10);
        b[0] = 11;
        assert_eq!(frame_hash(&a), frame_hash(&a.clone()));
        assert_ne!(frame_hash(&a), frame_hash(&b));
        assert_eq!(frame_hash(&a).len(), 16);
    }
}
