//! Детект смысловых сцен (REQ-00004).
//!
//! Сравнение кадров по уменьшенному изображению (480×270) с
//! морфологической фильтрацией маски различия (эрозия 3×3) и подтверждением
//! по времени (≥ 0,5 с). Эталон сравнения — **последняя подтверждённая
//! сцена**, а не предыдущий кадр: иначе движение курсора даёт лавину
//! ложных смен.
//!
//! Декод — FFmpeg (сырой видеопоток), математика — на Rust.

pub mod detector;
pub mod ffmpeg;
pub mod morph;

use std::path::Path;

use asisay_video_format::{format_timecode, frame_rel_path, Scene};

use crate::PipelineError;

pub use detector::{frame_hash, SceneBoundary, SceneDetector};
pub use ffmpeg::{FfmpegTools, GrayFrameReader, VideoMeta};
pub use morph::MIN_COMPONENT_PX;

/// Прямоугольник в долях кадра: `x0,y0,x1,y1` (0…1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Roi {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Roi {
    /// Перевести в пиксели кадра уменьшенного размера.
    pub fn to_pixels(self, width: usize, height: usize) -> (usize, usize, usize, usize) {
        let x0 = (self.x0.clamp(0.0, 1.0) * width as f64).round() as usize;
        let y0 = (self.y0.clamp(0.0, 1.0) * height as f64).round() as usize;
        let x1 = (self.x1.clamp(0.0, 1.0) * width as f64).round() as usize;
        let y1 = (self.y1.clamp(0.0, 1.0) * height as f64).round() as usize;
        (x0, y0, x1.max(x0), y1.max(y0))
    }
}

/// Пороги детекта — рабочие числа из разбора прототипа §4.5.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectParams {
    /// Размер кадра для сравнения.
    pub frame_width: u32,
    pub frame_height: u32,
    /// Ядро эрозии маски различия.
    pub erode_kernel: u32,
    /// Минимальная площадь крупной компоненты (курсор сюда не попадает).
    pub min_component_px: u64,
    /// Порог новой сцены — доля изменившегося кадра.
    pub scene_threshold: f64,
    /// Подтверждение по времени — гистерезис.
    pub confirm_seconds: f64,
    /// Исключить ROI веб-камеры (угол кадра).
    pub exclude_camera_roi: bool,
    /// Порог яркости разности (выше шума сжатия).
    pub brightness_threshold: u8,
    /// ROI, исключаемый из расчёта изменений (веб-камера).
    pub camera_roi: Option<Roi>,
    /// Отличать прокрутку документа от смены сцены (разбор §4.6).
    pub detect_scroll: bool,
    /// Параметры поиска прокрутки (обе оси: вертикальная и горизонтальная).
    pub scroll: morph::ScrollParams,
}

impl Default for DetectParams {
    fn default() -> Self {
        Self {
            frame_width: 480,
            frame_height: 270,
            erode_kernel: 3,
            min_component_px: MIN_COMPONENT_PX,
            scene_threshold: 0.015,
            confirm_seconds: 0.5,
            exclude_camera_roi: true,
            brightness_threshold: morph::BRIGHTNESS_DIFF_THRESHOLD,
            // Правая полоса — колонка участников (веб-камеры). Граница
            // откалибрована по эталонной записи: общий экран занимает
            // x < 0,73 кадра, правее — живая колонка участников.
            camera_roi: Some(Roi {
                x0: 0.73,
                y0: 0.0,
                x1: 1.0,
                y1: 1.0,
            }),
            detect_scroll: true,
            scroll: morph::ScrollParams::default(),
        }
    }
}

impl DetectParams {
    /// Действующий ROI в пикселях: `None`, если исключение выключено.
    pub fn camera_roi_pixels(&self, width: usize, height: usize) -> Option<(usize, usize, usize, usize)> {
        if !self.exclude_camera_roi {
            return None;
        }
        self.camera_roi.map(|roi| roi.to_pixels(width, height))
    }
}

/// Результат детекта: сцены плюс диагностика прогона.
#[derive(Debug, Clone)]
pub struct DetectResult {
    /// Сцены в порядке времени.
    pub scenes: Vec<Scene>,
    /// Границы сцен (секунды) — сырые данные детекта.
    pub boundaries: Vec<SceneBoundary>,
    /// Метаданные видеопотока.
    pub meta: VideoMeta,
    /// Число кадров, где отличие от эталона превышало порог.
    pub frames_above_threshold: u64,
    /// Число кадров, отброшенных как прокрутка документа.
    pub scroll_candidates: u64,
    /// Число обработанных кадров.
    pub frames_total: u64,
    /// Опорный (уменьшенный grayscale) кадр каждой сцены — для проверки
    /// границ глазами.
    pub reference_frames: Vec<Vec<u8>>,
    /// Номер кадра в исходном видео для каждой сцены — по нему слой кадров
    /// достаёт полноразмерный PNG (REQ-00005).
    pub reference_indices: Vec<u64>,
}

/// Каталог для дампа опорных кадров сцен (переменная окружения).
///
/// Нужен для ручной проверки границ: `ASISAY_DUMP_SCENE_FRAMES=<каталог>`
/// пишет уменьшенные grayscale-кадры сцен (`s001.gray` и далее).
const DUMP_ENV: &str = "ASISAY_DUMP_SCENE_FRAMES";

/// Детект сцен видеозаписи.
///
/// Декод через FFmpeg (сырой видеопоток уменьшенных grayscale-кадров),
/// математика — на Rust.
pub fn detect(video: &Path, params: &DetectParams) -> Result<Vec<Scene>, PipelineError> {
    Ok(detect_detailed(video, params)?.scenes)
}

/// Детект сцен с диагностикой прогона.
pub fn detect_detailed(
    video: &Path,
    params: &DetectParams,
) -> Result<DetectResult, PipelineError> {
    detect_with_tools(video, params, &FfmpegTools::from_env())
}

/// Детект сцен с явными инструментами FFmpeg (для тестов и CI).
pub fn detect_with_tools(
    video: &Path,
    params: &DetectParams,
    tools: &FfmpegTools,
) -> Result<DetectResult, PipelineError> {
    let meta = tools.probe(video)?;
    if meta.fps <= 0.0 {
        return Err(PipelineError::Invalid(format!(
            "некорректная частота кадров: {}",
            meta.fps
        )));
    }

    let width = params.frame_width as usize;
    let height = params.frame_height as usize;

    let mut reader = tools.open_gray_frames(video, params.frame_width, params.frame_height)?;
    let mut detector = SceneDetector::new(*params);
    let mut frame: Vec<u8> = Vec::with_capacity(width * height);
    let mut frames_total = 0u64;
    // Опорный кадр каждой сцены: первый кадр сцены — для первой,
    // кадр подтверждения — для последующих (он уже устойчив).
    let mut scene_frames: Vec<Vec<u8>> = Vec::new();
    // Номер опорного кадра каждой сцены в исходном видео: слой кадров
    // достаёт по нему полноразмерный PNG (REQ-00005).
    let mut scene_indices: Vec<u64> = Vec::new();

    while reader.next_frame(&mut frame).map_err(PipelineError::from)? {
        let time = frames_total as f64 / meta.fps;
        let confirmed = detector.push_frame(time, &frame);
        if confirmed.is_some() || scene_frames.is_empty() {
            scene_frames.push(frame.clone());
            scene_indices.push(frames_total);
        }
        frames_total += 1;
    }

    let boundaries = detector.finish(meta.duration);

    let scenes = boundaries
        .iter()
        .enumerate()
        .map(|(i, b)| {
            // Идентификатор сцены — начало сцены в миллисекундах от начала
            // записи (REQ-00020). Он постоянен: не зависит от позиции в
            // списке, не переименовывается при разбивке и слиянии.
            let t_start_ms = (b.t_start * 1000.0).round().max(0.0) as u64;
            let t_end_ms = (b.t_end * 1000.0).round().max(0.0) as u64;
            let scene_id = t_start_ms.min(u32::MAX as u64) as u32;
            Scene {
                scene_id,
                t_start: format_timecode(b.t_start),
                t_end: format_timecode(b.t_end),
                t_start_ms,
                t_end_ms,
                // Имя кадра привязано к идентификатору, а не к позиции:
                // после разбивки имена существующих кадров не меняются.
                frame: frame_rel_path(scene_id),
                ocr_text: String::new(),
                visual_desc: String::new(),
                utterances: Vec::new(),
                motion: "static".to_string(),
                hash: scene_frames
                    .get(i)
                    .map(|f| frame_hash(f))
                    .unwrap_or_else(|| "0".to_string()),
                ..Default::default()
            }
        })
        .collect();

    dump_scene_frames(&scene_frames);

    Ok(DetectResult {
        scenes,
        boundaries,
        meta,
        frames_above_threshold: detector.frames_above_threshold(),
        scroll_candidates: detector.scroll_candidates(),
        frames_total,
        reference_frames: scene_frames,
        reference_indices: scene_indices,
    })
}

/// Записать опорные кадры сцен, если задан `ASISAY_DUMP_SCENE_FRAMES`.
fn dump_scene_frames(frames: &[Vec<u8>]) {
    let Some(dir) = std::env::var_os(DUMP_ENV) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for (i, frame) in frames.iter().enumerate() {
        let path = dir.join(format!("s{:03}.gray", i + 1));
        let _ = std::fs::write(path, frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_params_match_analysis() {
        let p = DetectParams::default();
        assert_eq!((p.frame_width, p.frame_height), (480, 270));
        assert_eq!(p.erode_kernel, 3);
        assert_eq!(p.min_component_px, 650);
        assert!((p.scene_threshold - 0.015).abs() < 1e-9);
        assert!((p.confirm_seconds - 0.5).abs() < 1e-9);
        assert!(p.exclude_camera_roi);
        assert_eq!(p.brightness_threshold, 25);
        assert!(p.detect_scroll);
    }

    #[test]
    fn roi_converts_to_pixels() {
        let roi = Roi {
            x0: 0.5,
            y0: 0.0,
            x1: 1.0,
            y1: 0.5,
        };
        assert_eq!(roi.to_pixels(480, 270), (240, 0, 480, 135));
    }

    #[test]
    fn camera_roi_can_be_disabled() {
        let p = DetectParams {
            exclude_camera_roi: false,
            ..DetectParams::default()
        };
        assert_eq!(p.camera_roi_pixels(480, 270), None);
    }
}
