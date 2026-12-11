//! Цветной кадр сцены по требованию — REQ-00017.
//!
//! Цветной кадр — **независимый артефакт**: OCR-путь не меняется. Кадр,
//! подготовленный для OCR (`frames/sNNN.png`), остаётся серым бинаризованным
//! — иначе падает читаемость подписей слайда.
//!
//! Цвет берётся **по требованию**: кадр по времени сцены, а не на каждом
//! прогоне. Формат выбирает пользователь — PNG (чёткость) или JPEG
//! заданного качества (экономия места); по умолчанию JPEG q90.
//!
//! Кадр лежит в отдельном каталоге `frames_color/`, имя файла —
//! `sNNN.color.png` или `sNNN.color.jpg`: расширение соответствует
//! выбранному формату. Ссылка на кадр попадает **в запись сцены** полем
//! `frame_color` — сцена сама указывает на свой цветной кадр, и видно, у
//! какой сцены цветного кадра нет.
//!
//! **Системы координат.** ROI и блоки машинного OCR живут в пикселях
//! *бинаризованного* кадра (то есть ×3 к натуральным, REQ-00015), цветной
//! кадр — в натуральном разрешении источника. Фактор апскейла берётся из
//! `meta.json` (`frame.upscale`), а не зашивается в код.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use asisay_video_format::{parse_timecode, PipelineMeta, Roi, Scene};

use crate::scene::FfmpegTools;
use crate::PipelineError;

/// Каталог цветных кадров в каталоге результата.
pub const FRAMES_COLOR_DIR: &str = "frames_color";

/// Качество JPEG по умолчанию (REQ-00017).
pub const DEFAULT_JPEG_QUALITY: u8 = 90;

/// Формат цветного кадра — выбирает пользователь (REQ-00017).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorFormat {
    /// PNG — без потерь, файл больше.
    Png,
    /// JPEG заданного качества — файл меньше.
    Jpeg,
}

impl ColorFormat {
    /// Расширение файла кадра — по выбранному формату.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    /// Имя формата — для показа пользователю.
    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
        }
    }

    /// Разобрать имя формата: `png` | `jpeg` | `jpg`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpeg" | "jpg" => Some(Self::Jpeg),
            _ => None,
        }
    }
}

impl Default for ColorFormat {
    /// По умолчанию — JPEG q90: экономия места (REQ-00017).
    fn default() -> Self {
        Self::Jpeg
    }
}

/// Параметры цветного кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorParams {
    /// Формат файла.
    pub format: ColorFormat,
    /// Качество JPEG, 1…100.
    pub jpeg_quality: u8,
}

impl Default for ColorParams {
    fn default() -> Self {
        Self {
            format: ColorFormat::default(),
            jpeg_quality: DEFAULT_JPEG_QUALITY,
        }
    }
}

/// Имя файла цветного кадра: `sNNNNNNNNN.color.png` / `sNNNNNNNNN.color.jpg`.
///
/// `scene_id` — идентификатор сцены: имя привязано к нему, а не к позиции в
/// представлении, поэтому после разбивки имена не переименовываются
/// (REQ-00020).
pub fn file_name(scene_id: u32, format: ColorFormat) -> String {
    format!("s{scene_id:09}.color.{}", format.extension())
}

/// Кадр из видео в PNG: натуральное разрешение, без апскейла и бинаризации.
///
/// `-ss` перед `-i` — тот же приём, что и в сером кадре: кадр по времени
/// сцены берётся точно (см. [`crate::scene::FfmpegTools::grab_gray_frame`]).
pub fn grab_color_png(
    tools: &FfmpegTools,
    video: &Path,
    time: f64,
) -> Result<Vec<u8>, PipelineError> {
    let output = crate::spawn::command(&tools.ffmpeg)
        .args(["-v", "error", "-nostdin", "-ss"])
        .arg(format!("{time:.6}"))
        .arg("-i")
        .arg(video)
        .args([
            "-frames:v",
            "1",
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "-",
        ])
        .output()
        .map_err(|e| {
            PipelineError::Io(format!(
                "не удалось запустить ffmpeg ({}): {e}",
                tools.ffmpeg.display()
            ))
        })?;

    if !output.status.success() {
        return Err(PipelineError::Io(format!(
            "ffmpeg не отдал цветной кадр на {time:.3} с: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    if output.stdout.is_empty() {
        return Err(PipelineError::Io(format!(
            "пустой цветной кадр на {time:.3} с"
        )));
    }
    Ok(output.stdout)
}

/// Записать цветной кадр в файл выбранного формата.
///
/// PNG сохраняется как есть — без перекодирования. JPEG кодируется с
/// заданным качеством (по умолчанию q90).
pub fn write_color_frame(
    tools: &FfmpegTools,
    video: &Path,
    time: f64,
    path: &Path,
    params: &ColorParams,
) -> Result<(), PipelineError> {
    let png = grab_color_png(tools, video, time)?;
    match params.format {
        ColorFormat::Png => {
            std::fs::write(path, &png)
                .map_err(|e| PipelineError::Io(format!("запись кадра {}: {e}", path.display())))?;
        }
        ColorFormat::Jpeg => {
            let image = image::load_from_memory(&png)
                .map_err(|e| PipelineError::Io(format!("разбор кадра на {time:.3} с: {e}")))?;
            let rgb = image.to_rgb8();
            let file = File::create(path)
                .map_err(|e| PipelineError::Io(format!("создание {}: {e}", path.display())))?;
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                file,
                params.jpeg_quality.clamp(1, 100),
            );
            encoder
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|e| {
                    PipelineError::Io(format!("кодирование JPEG {}: {e}", path.display()))
                })?;
        }
    }
    Ok(())
}

/// Фактор апскейла кадра — из метаданных прогона (`frame.upscale`).
///
/// Фактор нужен для маппинга ROI: выделение живёт в пикселях бинаризованного
/// кадра, цветной кадр — в натуральном разрешении. Значение берётся из
/// артефакта, а не зашивается в код.
pub fn upscale_from_meta(meta: &PipelineMeta) -> Result<u32, PipelineError> {
    let raw = meta.params.get("frame.upscale").ok_or_else(|| {
        PipelineError::Invalid(
            "в метаданных нет параметра frame.upscale: пересчёт координат выделения невозможен"
                .into(),
        )
    })?;
    let factor: u32 = raw.trim().parse().map_err(|_| {
        PipelineError::Invalid(format!("не разобран параметр frame.upscale: {raw}"))
    })?;
    if factor == 0 {
        return Err(PipelineError::Invalid(format!(
            "некорректный параметр frame.upscale: {raw}"
        )));
    }
    Ok(factor)
}

/// Перевести выделение из пикселей бинаризованного кадра в пиксели цветного.
pub fn map_roi_to_color(roi: &Roi, upscale: u32) -> Roi {
    let factor = upscale.max(1) as f32;
    Roi {
        x: roi.x / factor,
        y: roi.y / factor,
        width: roi.width / factor,
        height: roi.height / factor,
    }
}

/// Перевести выделение из пикселей цветного кадра в пиксели бинаризованного.
pub fn map_roi_to_frame(roi: &Roi, upscale: u32) -> Roi {
    let factor = upscale.max(1) as f32;
    Roi {
        x: roi.x * factor,
        y: roi.y * factor,
        width: roi.width * factor,
        height: roi.height * factor,
    }
}

/// Время кадра сцены, секунды.
///
/// Слой кадров берёт кадр по опорному кадру сцены (`index / fps`), поэтому
/// цветной кадр берётся по тому же времени — иначе он показывал бы другой
/// момент записи. Опорные кадры лежат в метаданных
/// (`detect.reference_indices`) и привязаны к идентификатору сцены
/// (REQ-00020); старый формат — массив по позиции — читается по позиции.
pub fn scene_time(
    position: usize,
    scene_id: u32,
    fps: f64,
    scene: &Scene,
    meta: &PipelineMeta,
) -> f64 {
    if let Some(raw) = meta.params.get("detect.reference_indices") {
        if let Ok(map) = serde_json::from_str::<BTreeMap<String, u64>>(raw) {
            if let Some(index) = map.get(&scene_id.to_string()) {
                if fps > 0.0 {
                    return *index as f64 / fps;
                }
            }
        } else if let Ok(list) = serde_json::from_str::<Vec<u64>>(raw) {
            if let Some(index) = list.get(position) {
                if fps > 0.0 {
                    return *index as f64 / fps;
                }
            }
        }
    }
    parse_timecode(&scene.t_start).unwrap_or(0.0)
}

/// Итог получения цветного кадра для сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorFrameOutcome {
    /// Сцена после записи ссылки на кадр.
    pub scene: Scene,
    /// Путь к кадру относительно каталога результата.
    pub relative: String,
    /// Выделение сцены в координатах цветного кадра (если есть).
    pub roi_color: Option<Roi>,
}

/// Получить цветные кадры сцен из готового каталога результата.
///
/// Видео заново не декодируется целиком: нужен только кадр по времени сцены.
/// Сцена получает ссылку на свой цветной кадр (`frame_color`) — видно, у
/// какой сцены цветного кадра нет.
///
/// `scene_ids` — номера сцен; пустой список — все сцены подряд.
pub fn color_frames(
    out: &Path,
    video: &Path,
    scene_ids: &[u32],
    params: &ColorParams,
    tools: &FfmpegTools,
) -> Result<Vec<ColorFrameOutcome>, PipelineError> {
    let mut scenes = crate::pipeline::read_scenes(out)?;
    if scenes.is_empty() {
        return Err(PipelineError::Invalid(
            "слой сцен пуст: цветной кадр снимать не с чего".into(),
        ));
    }
    let meta = crate::pipeline::read_meta(out);

    // Позиции сцен: по номерам из запроса либо все сцены подряд. Проверка
    // номера идёт до видео: о несуществующей сцене нужно сказать сразу, не
    // трогая файл.
    let positions: Vec<usize> = if scene_ids.is_empty() {
        (0..scenes.len()).collect()
    } else {
        let mut found = Vec::with_capacity(scene_ids.len());
        for id in scene_ids {
            let position = scenes
                .iter()
                .position(|scene| scene.scene_id == *id)
                .ok_or_else(|| PipelineError::Invalid(format!("сцена не найдена: {id}")))?;
            found.push(position);
        }
        found
    };

    let video_meta = tools.probe(video)?;
    if video_meta.fps <= 0.0 {
        return Err(PipelineError::Invalid(format!(
            "некорректная частота кадров: {}",
            video_meta.fps
        )));
    }

    // Выделение сцены переводится в координаты цветного кадра: фактор
    // апскейла берётся из метаданных.
    let factor = if scenes.iter().any(|scene| scene.roi.is_some()) {
        Some(upscale_from_meta(&meta)?)
    } else {
        None
    };

    let dir = out.join(FRAMES_COLOR_DIR);
    std::fs::create_dir_all(&dir)?;

    let times: Vec<f64> = positions
        .iter()
        .map(|position| {
            let scene = &scenes[*position];
            scene_time(*position, scene.scene_id, video_meta.fps, scene, &meta)
        })
        .collect();

    // Кадры снимаются параллельно: декод кадра — работа ffmpeg, она ждёт
    // ввода-вывода и грузит CPU.
    let written: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::with_capacity(positions.len()));
    let errors: Mutex<Vec<PipelineError>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    let threads = crate::frame::extract::thread_count(positions.len());

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let item = next.fetch_add(1, Ordering::Relaxed);
                    if item >= positions.len() {
                        break;
                    }
                    let position = positions[item];
                    let path = dir.join(file_name(scenes[position].scene_id, params.format));
                    match write_color_frame(tools, video, times[item], &path, params) {
                        Ok(()) => written.lock().expect("счётчик путей").push((item, path)),
                        // Ошибка одного кадра не должна блокировать остальные.
                        Err(error) => errors.lock().expect("счётчик ошибок").push(error),
                    }
                }
            });
        }
    });

    if let Some(error) = errors.into_inner().expect("счётчик ошибок").into_iter().next() {
        return Err(error);
    }

    // Ссылки на кадры пишутся в слой сцен: сцена сама указывает на свой
    // цветной кадр.
    let mut outcomes = Vec::with_capacity(positions.len());
    for position in &positions {
        let relative = format!(
            "{FRAMES_COLOR_DIR}/{}",
            file_name(scenes[*position].scene_id, params.format)
        );
        scenes[*position].frame_color = Some(relative.clone());
        let roi = scenes[*position].roi;
        outcomes.push(ColorFrameOutcome {
            scene: scenes[*position].clone(),
            relative,
            roi_color: roi.map(|roi| map_roi_to_color(&roi, factor.unwrap_or(1))),
        });
    }
    crate::pipeline::write_scenes(out, &scenes)?;

    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta_with_upscale(value: &str) -> PipelineMeta {
        let mut meta = PipelineMeta::default();
        meta.params.insert("frame.upscale".into(), value.into());
        meta
    }

    #[test]
    fn default_format_is_jpeg_q90() {
        let params = ColorParams::default();
        assert_eq!(params.format, ColorFormat::Jpeg);
        assert_eq!(params.jpeg_quality, 90);
    }

    #[test]
    fn file_name_follows_the_chosen_format() {
        // Имя привязано к идентификатору сцены (REQ-00020).
        assert_eq!(file_name(0, ColorFormat::Png), "s000000000.color.png");
        assert_eq!(file_name(0, ColorFormat::Jpeg), "s000000000.color.jpg");
        assert_eq!(file_name(42, ColorFormat::Png), "s000000042.color.png");
        assert_eq!(file_name(1360000, ColorFormat::Jpeg), "s001360000.color.jpg");
    }

    #[test]
    fn format_is_parsed_from_a_name() {
        assert_eq!(ColorFormat::parse("png"), Some(ColorFormat::Png));
        assert_eq!(ColorFormat::parse("PNG"), Some(ColorFormat::Png));
        assert_eq!(ColorFormat::parse("jpeg"), Some(ColorFormat::Jpeg));
        assert_eq!(ColorFormat::parse("jpg"), Some(ColorFormat::Jpeg));
        assert_eq!(ColorFormat::parse("webp"), None);
    }

    #[test]
    fn upscale_is_taken_from_meta() {
        assert_eq!(upscale_from_meta(&meta_with_upscale("3")).unwrap(), 3);
        // Без параметра пересчёт координат невозможен — это ошибка, а не
        // молчаливое значение по умолчанию.
        let err = upscale_from_meta(&PipelineMeta::default()).expect_err("параметра нет");
        assert!(err.to_string().contains("frame.upscale"), "{err}");
        assert!(upscale_from_meta(&meta_with_upscale("0")).is_err());
    }

    #[test]
    fn roi_maps_from_binarized_frame_to_color_frame() {
        // Выделение живёт в пикселях бинаризованного кадра (×3), цветной
        // кадр — в натуральном разрешении.
        let roi = Roi {
            x: 300.0,
            y: 150.0,
            width: 600.0,
            height: 120.0,
        };
        let color = map_roi_to_color(&roi, 3);
        assert_eq!(color.x, 100.0);
        assert_eq!(color.y, 50.0);
        assert_eq!(color.width, 200.0);
        assert_eq!(color.height, 40.0);

        // Обратный пересчёт возвращает исходные координаты.
        let back = map_roi_to_frame(&color, 3);
        assert_eq!(back.x, roi.x);
        assert_eq!(back.y, roi.y);
        assert_eq!(back.width, roi.width);
        assert_eq!(back.height, roi.height);
    }

    #[test]
    fn scene_time_uses_the_reference_index_from_meta() {
        let mut meta = meta_with_upscale("3");
        // Опорные кадры привязаны к идентификатору сцены (REQ-00020).
        meta.params
            .insert("detect.reference_indices".into(), "{\"1\":90,\"2\":120}".into());
        let scene = Scene {
            scene_id: 2,
            t_start: "00:00:10.000".into(),
            t_end: "00:00:20.000".into(),
            frame: "frames/s000000002.png".into(),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "0".into(),
            ..Default::default()
        };
        // Опорный кадр 120 при 10 fps — 12 секунд, а не начало сцены (10 с).
        assert!((scene_time(1, 2, 10.0, &scene, &meta) - 12.0).abs() < 1e-9);
        // Без опорных кадров берётся начало сцены.
        assert!(
            (scene_time(1, 2, 10.0, &scene, &meta_with_upscale("3")) - 10.0).abs() < 1e-9
        );
    }

    #[test]
    fn missing_scene_is_reported() {
        let dir = std::env::temp_dir().join(format!("asisay-color-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("каталог");
        crate::pipeline::write_scenes(
            &dir,
            &[Scene {
                scene_id: 1,
                t_start: "00:00:00.000".into(),
                t_end: "00:00:10.000".into(),
                frame: "frames/s001.png".into(),
                ocr_text: String::new(),
                visual_desc: String::new(),
                utterances: Vec::new(),
                motion: "static".into(),
                hash: "0".into(),
                ..Default::default()
            }],
        )
        .expect("сцены записаны");

        let tools = FfmpegTools::new("ffmpeg", "ffprobe");
        let err = color_frames(
            &dir,
            Path::new("video.mp4"),
            &[7],
            &ColorParams::default(),
            &tools,
        )
        .expect_err("сцены нет");
        assert!(err.to_string().contains("сцена не найдена"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
