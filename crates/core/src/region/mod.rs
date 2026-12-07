//! Ручное распознавание текста в выделенном фрагменте кадра — REQ-00015.
//!
//! Пользователь выделяет прямоугольник на кадре сцены и получает текст
//! именно этого фрагмента — чтобы исправить то, что автоматический OCR
//! пропустил или прочитал неверно.
//!
//! Схема гибридная: сначала локальный OCR кропа (движок
//! `paddleocr_rs_onnx`, офлайн, REQ-00011), при сомнении — обращение к
//! корпоративной vision-модели, которой уходит **кроп**, а не полный кадр.
//! Порог сомнения задаётся конфигурацией (`agent.region.min_confidence`),
//! а не кодом.
//!
//! **Координаты ROI** — в пикселях файла кадра (`frames/sNNN.png`). В этой же
//! системе лежат блоки машинного OCR ([`asisay_video_format::TextBlock`]), и
//! выделение сопоставляется с ними без пересчёта: блок, целиком попавший в
//! выделение, заменяется ручным текстом, остальные сохраняются.
//!
//! Результат не затирает машинный `ocr_text`: он лежит в отдельных полях
//! записи сцены (`roi`, `ocr_regions`), а эффективный текст сцены
//! ([`effective_text`]) считается из блоков и ручных результатов.
//!
//! Ошибка модели не ломает сцену: результат не сохраняется, причина
//! возвращается вызывающему.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use asisay_video_format::{OcrRegion, Roi, Scene, TextBlock};

use crate::agent::config::AgentParams;
use crate::frame::ocr;
use crate::PipelineError;

pub mod model;
pub mod prompt;

/// Движок локального OCR — как он назван в конфигурации слоя кадров.
pub const ENGINE_LOCAL: &str = "paddleocr_rs_onnx";

/// Рабочая длинная сторона детектора текста.
///
/// Детектор уменьшает изображение до этой стороны, но не увеличивает: кроп
/// меньше неё остаётся мелким, и текст в нём не находится. Поэтому кроп
/// увеличивается до этой стороны — тогда детектор работает с ним как с
/// полным кадром.
pub const DETECTOR_LONG_SIDE: u32 = 960;

/// Максимальный апскейл кропа: больше трёх — уже артефакты вместо текста.
pub const MAX_CROP_UPSCALE: u32 = 4;

/// Порог уверенности блока, ниже которого блок не считается текстом.
///
/// Ниже общего порога слоя кадров (0,5): в выделенном фрагменте важна сама
/// оценка уверенности — по ней решается, звать ли модель.
pub const MIN_BLOCK_CONFIDENCE: f32 = 0.1;

/// Параметры распознавания фрагмента — из конфигурации (`agent.region`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionParams {
    /// Порог сомнения: уверенность локального OCR ниже — зовём модель.
    pub min_confidence: f32,
    /// Ширина кропа перед отправкой в модель, пикселей (0 — не ужимать).
    pub crop_max_width: u32,
    /// Качество JPEG кропа: 1…100.
    pub crop_jpeg_quality: u8,
}

impl Default for RegionParams {
    fn default() -> Self {
        Self {
            // Подписи слайда читаются с уверенностью 0,7…1,0, шум из иконок —
            // 0,14…0,41 (замер на эталонной записи, слой кадров). Порог стоит
            // на верхней границе «мусора»: ниже — результат вызывает сомнение.
            min_confidence: 0.7,
            crop_max_width: 1280,
            crop_jpeg_quality: 80,
        }
    }
}

/// Результат распознавания фрагмента — то, что уходит в запись сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionOutcome {
    /// Выделение, к которому относится результат.
    pub roi: Roi,
    /// Распознанный текст.
    pub text: String,
    /// Движок, который дал текст: локальный OCR или vision-модель.
    pub engine: String,
    /// Уверенность движка; у модельного результата — `None`.
    pub confidence: Option<f32>,
    /// Дата получения результата (ISO-8601).
    pub created: String,
}

/// Результат локального OCR кропа.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalOutcome {
    /// Текст кропа.
    pub text: String,
    /// Уверенность: среднее по блокам, взвешенное длиной их текста.
    pub confidence: f32,
    /// Блоков найдено.
    pub blocks: usize,
}

/// Итог сохранения ручного результата в сцену.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionApply {
    /// Сцена после сохранения или отката.
    pub scene: Scene,
    /// Сцен в представлении после пересборки.
    pub scenes: usize,
    /// Реплик в представлении после пересборки.
    pub utterances: usize,
    /// Объём представления, токенов (оценка).
    pub representation_tokens: usize,
}

/// Вырезать фрагмент кадра по ROI и подготовить его к OCR и к модели.
///
/// Кадр читается из файла (`frames/sNNN.png`), выделение вырезается по
/// координатам пикселей этого файла. Кроп увеличивается до рабочей стороны
/// детектора: маленький фрагмент иначе остаётся слишком мелким и текст в
/// нём не находится.
pub fn crop(frame: &Path, roi: &Roi) -> Result<image::DynamicImage, PipelineError> {
    if roi.width <= 0.0 || roi.height <= 0.0 {
        return Err(PipelineError::Invalid(
            "выделение пустое: нужен прямоугольник с положительными шириной и высотой".into(),
        ));
    }

    let source = image::open(frame).map_err(|e| {
        PipelineError::Io(format!("чтение кадра {}: {e}", frame.display()))
    })?;
    let (width, height) = (source.width(), source.height());

    let x = roi.x.floor().max(0.0) as u32;
    let y = roi.y.floor().max(0.0) as u32;
    let right = (roi.x + roi.width).ceil().max(0.0) as u32;
    let bottom = (roi.y + roi.height).ceil().max(0.0) as u32;

    if x >= width || y >= height || right > width || bottom > height {
        return Err(PipelineError::Invalid(format!(
            "выделение выходит за границы кадра {width}×{height}: \
             ({x},{y})-({right},{bottom})"
        )));
    }

    let gray = source.to_luma8();
    let piece = image::imageops::crop_imm(&gray, x, y, right - x, bottom - y).to_image();

    let long = piece.width().max(piece.height());
    if long >= DETECTOR_LONG_SIDE {
        return Ok(image::DynamicImage::ImageLuma8(piece));
    }
    let factor = (DETECTOR_LONG_SIDE.div_ceil(long)).min(MAX_CROP_UPSCALE).max(1);
    let width = piece.width() * factor;
    let height = piece.height() * factor;
    let scaled = image::imageops::resize(&piece, width, height, image::imageops::FilterType::Lanczos3);
    Ok(image::DynamicImage::ImageLuma8(scaled))
}

/// Локальный OCR кропа: текст и уверенность.
///
/// Уверенность — среднее по блокам, взвешенное длиной их текста: короткий
/// мусорный блок не должен ронять уверенность длинной читаемой строки.
pub fn recognize_local(
    engine: &paddleocr_rs_onnx::OcrEngine,
    crop: &image::DynamicImage,
) -> Result<LocalOutcome, PipelineError> {
    // Порог локального OCR здесь ниже общего: слабый текст не отбрасывается
    // молча, а попадает в оценку уверенности и решает, звать ли модель.
    let blocks = ocr::recognize_image(engine, crop, MIN_BLOCK_CONFIDENCE)?;
    let mut weighted = 0.0f32;
    let mut weight = 0.0f32;
    for block in &blocks {
        let length = block.text.trim().chars().count().max(1) as f32;
        weighted += block.confidence * length;
        weight += length;
    }
    let confidence = if weight > 0.0 { weighted / weight } else { 0.0 };
    Ok(LocalOutcome {
        text: ocr::blocks_to_text(&blocks),
        confidence,
        blocks: blocks.len(),
    })
}

/// Хватает ли локального результата, чтобы не звать модель.
///
/// Сомнение — пустой текст или уверенность ниже порога конфигурации.
pub fn is_confident(outcome: &LocalOutcome, params: &RegionParams) -> bool {
    !outcome.text.trim().is_empty() && outcome.confidence >= params.min_confidence
}

/// Распознать фрагмент кадра: локальный OCR, при сомнении — модель.
///
/// `model` вызывается только когда локального результата не хватает; он
/// получает кроп и возвращает `(текст, идентификатор движка)`. Ошибка модели
/// возвращается вызывающему — сцена при этом не меняется.
pub fn recognize<F>(
    frame: &Path,
    roi: &Roi,
    params: &RegionParams,
    engine: &paddleocr_rs_onnx::OcrEngine,
    model: F,
) -> Result<RegionOutcome, PipelineError>
where
    F: FnOnce(&image::DynamicImage) -> Result<(String, String), PipelineError>,
{
    let crop = crop(frame, roi)?;
    let local = recognize_local(engine, &crop)?;

    if is_confident(&local, params) {
        return Ok(RegionOutcome {
            roi: *roi,
            text: local.text,
            engine: ENGINE_LOCAL.to_string(),
            confidence: Some(local.confidence),
            created: now_iso(),
        });
    }

    // Сомнение: в модель уходит кроп, а не полный кадр.
    let (text, engine) = model(&crop)?;
    if text.trim().is_empty() {
        return Err(PipelineError::Invalid(
            "модель не нашла текста в выделенной области".into(),
        ));
    }
    Ok(RegionOutcome {
        roi: *roi,
        text,
        engine,
        confidence: None,
        created: now_iso(),
    })
}

/// Распознать фрагмент кадра сцены — полный путь с учётом конфигурации.
///
/// Сцена берётся из каталога результата, выделение вырезается из её кадра и
/// распознаётся: сначала локально, при сомнении — моделью, которой уходит
/// кроп. Конфигурация (`agent.region`) задаёт порог сомнения и параметры
/// отправки кропа; без конфигурации работает только локальный путь.
///
/// Результат не сохраняется — это делает вызывающий ([`apply`] или откат
/// [`rollback`]): так один и тот же распознанный текст можно сначала
/// показать пользователю.
pub fn recognize_scene(
    out: &Path,
    scene_id: u32,
    roi: &Roi,
    agent: &AgentParams,
) -> Result<RegionOutcome, PipelineError> {
    let scenes = crate::pipeline::read_scenes(out)?;
    let scene = scenes
        .iter()
        .find(|scene| scene.scene_id == scene_id)
        .ok_or_else(|| PipelineError::Invalid(format!("сцена не найдена: {scene_id}")))?;
    let frame = out.join(&scene.frame);

    let config = model::load_config(out, agent)?;
    let params = config
        .as_ref()
        .map(|config| config.region_params())
        .unwrap_or_default();

    let models = ocr::ensure_models(&ocr::models_dir())?;
    let engine = models.engine()?;

    let crop = crop(&frame, roi)?;
    let local = recognize_local(&engine, &crop)?;
    if is_confident(&local, &params) {
        return Ok(RegionOutcome {
            roi: *roi,
            text: local.text,
            engine: ENGINE_LOCAL.to_string(),
            confidence: Some(local.confidence),
            created: now_iso(),
        });
    }

    // Сомнение: в модель уходит кроп выделения, а не кадр целиком.
    let Some(client) = model::resolve_client(out, agent)? else {
        return Err(PipelineError::Invalid(format!(
            "локальный OCR неуверенный (уверенность {:.2} при пороге {:.2}), \
             а модель недоступна: не найдена конфигурация моделей",
            local.confidence, params.min_confidence
        )));
    };
    let (text, engine) = model::recognize_crop(&client, &crop, &params, roi)?;
    Ok(RegionOutcome {
        roi: *roi,
        text,
        engine,
        confidence: None,
        created: now_iso(),
    })
}

/// Сохранить результат распознавания в сцену и пересобрать производные слои.
///
/// В сцене один результат: повторное распознавание заменяет прежний —
/// иначе в представлении накапливались бы дубли одного и того же места.
/// Производные слои (join и индекс) пересобираются по файлам: декод видео,
/// детект сцен, OCR и ASR не повторяются (REQ-00009, REQ-00015).
pub fn apply(
    out: &Path,
    scene_id: u32,
    outcome: &RegionOutcome,
    params: &crate::pipeline::RunParams,
) -> Result<RegionApply, PipelineError> {
    let mut scenes = crate::pipeline::read_scenes(out)?;
    let position = scenes
        .iter()
        .position(|scene| scene.scene_id == scene_id)
        .ok_or_else(|| PipelineError::Invalid(format!("сцена не найдена: {scene_id}")))?;

    {
        let scene = &mut scenes[position];
        scene.roi = Some(outcome.roi);
        scene.ocr_regions = vec![OcrRegion {
            roi: outcome.roi,
            text: outcome.text.clone(),
            engine: outcome.engine.clone(),
            confidence: outcome.confidence,
            created: outcome.created.clone(),
        }];
    }

    crate::pipeline::write_scenes(out, &scenes)?;
    let summary = crate::pipeline::rebuild_derived(out, params)?;

    Ok(RegionApply {
        scene: scenes[position].clone(),
        scenes: summary.scenes,
        utterances: summary.utterances,
        representation_tokens: summary.representation_tokens,
    })
}

/// Откатить ручной результат: вернуть сцене машинный текст.
///
/// Убираются и выделение, и результат — сцена возвращается в машинное
/// состояние целиком; производные слои пересобираются, как при сохранении.
pub fn rollback(
    out: &Path,
    scene_id: u32,
    params: &crate::pipeline::RunParams,
) -> Result<RegionApply, PipelineError> {
    let mut scenes = crate::pipeline::read_scenes(out)?;
    let position = scenes
        .iter()
        .position(|scene| scene.scene_id == scene_id)
        .ok_or_else(|| PipelineError::Invalid(format!("сцена не найдена: {scene_id}")))?;

    {
        let scene = &mut scenes[position];
        scene.roi = None;
        scene.ocr_regions.clear();
    }

    crate::pipeline::write_scenes(out, &scenes)?;
    let summary = crate::pipeline::rebuild_derived(out, params)?;

    Ok(RegionApply {
        scene: scenes[position].clone(),
        scenes: summary.scenes,
        utterances: summary.utterances,
        representation_tokens: summary.representation_tokens,
    })
}

/// Эффективный текст сцены: машинные блоки, перекрытые выделением, заменены
/// ручным текстом; остальные сохранены.
///
/// Без ручных результатов текст сцены возвращается как есть — артефакты,
/// записанные до REQ-00015, читаются без изменений.
pub fn effective_text(scene: &Scene) -> String {
    if scene.ocr_regions.is_empty() {
        return scene.ocr_text.clone();
    }

    // Блоков нет — перекрытие вычислить нечем (артефакт записан до
    // REQ-00015). Машинный текст сохраняется, ручной добавляется.
    if scene.ocr_blocks.is_empty() {
        let mut parts = vec![scene.ocr_text.trim().to_string()];
        for region in &scene.ocr_regions {
            let text = region.text.trim();
            if !text.is_empty() {
                parts.push(text.to_string());
            }
        }
        return parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }

    let mut items: Vec<TextBlock> = Vec::with_capacity(scene.ocr_blocks.len() + scene.ocr_regions.len());
    for block in &scene.ocr_blocks {
        if covered(scene, block) {
            continue;
        }
        items.push(block.clone());
    }
    for region in &scene.ocr_regions {
        let text = region.text.trim();
        if text.is_empty() {
            continue;
        }
        items.push(TextBlock {
            text: text.to_string(),
            confidence: region.confidence.unwrap_or(1.0),
            x: region.roi.x,
            y: region.roi.y,
            width: region.roi.width,
            height: region.roi.height,
        });
    }
    items.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    ocr::blocks_to_text(&items)
}

/// Покрыт ли блок выделением: блок целиком внутри выделения заменяется.
fn covered(scene: &Scene, block: &TextBlock) -> bool {
    scene
        .ocr_regions
        .iter()
        .any(|region| region.roi.covers(block.x, block.y, block.width, block.height))
}

/// Текущая дата и время в ISO-8601 (UTC).
pub fn now_iso() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// Дата по числу дней от эпохи Unix (алгоритм Howard'а Хиннанта).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 { shifted } else { shifted - 146_096 } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roi(x: f32, y: f32, width: f32, height: f32) -> Roi {
        Roi {
            x,
            y,
            width,
            height,
        }
    }

    fn block(text: &str, x: f32, y: f32, width: f32, height: f32) -> TextBlock {
        TextBlock {
            text: text.to_string(),
            confidence: 0.9,
            x,
            y,
            width,
            height,
        }
    }

    fn scene() -> Scene {
        Scene {
            scene_id: 1,
            t_start: "00:00:00.000".into(),
            t_end: "00:00:10.000".into(),
            frame: "frames/s001.png".into(),
            ocr_text: "Заголовок\nПодпись".into(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "0".into(),
            ..Default::default()
        }
    }

    #[test]
    fn scene_without_manual_result_keeps_machine_text() {
        let scene = scene();
        assert_eq!(effective_text(&scene), "Заголовок\nПодпись");
    }

    #[test]
    fn covered_block_is_replaced_by_manual_text() {
        let mut scene = scene();
        scene.ocr_blocks = vec![
            block("Заголовок", 10.0, 10.0, 100.0, 20.0),
            block("Подпись", 10.0, 60.0, 100.0, 20.0),
        ];
        let area = roi(0.0, 0.0, 200.0, 40.0);
        scene.roi = Some(area);
        scene.ocr_regions = vec![OcrRegion {
            roi: area,
            text: "Заголовок вручную".into(),
            engine: ENGINE_LOCAL.into(),
            confidence: Some(0.95),
            created: "2026-12-07T00:00:00Z".into(),
        }];

        let text = effective_text(&scene);
        assert!(text.contains("Заголовок вручную"), "ручной текст: {text}");
        assert!(text.contains("Подпись"), "непокрытый блок сохранён: {text}");
        assert!(
            !text.contains("Заголовок\n"),
            "покрытый блок заменён: {text}"
        );
    }

    #[test]
    fn block_outside_selection_is_kept() {
        let mut scene = scene();
        scene.ocr_blocks = vec![block("Подпись", 10.0, 60.0, 100.0, 20.0)];
        let area = roi(0.0, 0.0, 200.0, 40.0);
        scene.roi = Some(area);
        scene.ocr_regions = vec![OcrRegion {
            roi: area,
            text: "Ручной текст".into(),
            engine: ENGINE_LOCAL.into(),
            confidence: None,
            created: "2026-12-07T00:00:00Z".into(),
        }];

        let text = effective_text(&scene);
        assert!(text.contains("Подпись"), "блок вне выделения сохранён: {text}");
        assert!(text.contains("Ручной текст"), "ручной текст добавлен: {text}");
    }

    #[test]
    fn legacy_scene_without_blocks_keeps_machine_text() {
        let mut scene = scene();
        let area = roi(0.0, 0.0, 200.0, 40.0);
        scene.ocr_regions = vec![OcrRegion {
            roi: area,
            text: "Ручной текст".into(),
            engine: ENGINE_LOCAL.into(),
            confidence: None,
            created: "2026-12-07T00:00:00Z".into(),
        }];

        let text = effective_text(&scene);
        assert!(text.contains("Заголовок"), "машинный текст сохранён: {text}");
        assert!(text.contains("Ручной текст"), "ручной текст добавлен: {text}");
    }

    #[test]
    fn local_result_below_threshold_is_doubtful() {
        let params = RegionParams {
            min_confidence: 0.7,
            ..RegionParams::default()
        };
        let weak = LocalOutcome {
            text: "что-то".into(),
            confidence: 0.5,
            blocks: 1,
        };
        assert!(!is_confident(&weak, &params));
        let empty = LocalOutcome::default();
        assert!(!is_confident(&empty, &params));
        let strong = LocalOutcome {
            text: "что-то".into(),
            confidence: 0.9,
            blocks: 1,
        };
        assert!(is_confident(&strong, &params));
    }

    #[test]
    fn crop_outside_the_frame_is_rejected() {
        let dir = std::env::temp_dir().join(format!("asisay-region-crop-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let frame = dir.join("s001.png");
        image::GrayImage::from_pixel(100, 80, image::Luma([255]))
            .save(&frame)
            .expect("кадр записан");

        let error = crop(&frame, &roi(50.0, 50.0, 200.0, 200.0)).expect_err("выделение вне кадра");
        assert!(error.to_string().contains("выходит за границы"), "{error}");

        let empty = crop(&frame, &roi(0.0, 0.0, 0.0, 10.0)).expect_err("пустое выделение");
        assert!(empty.to_string().contains("пустое"), "{empty}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crop_is_taken_from_the_frame_and_enlarged() {
        let dir = std::env::temp_dir().join(format!("asisay-region-crop-b-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let frame = dir.join("s001.png");
        image::GrayImage::from_pixel(200, 100, image::Luma([255]))
            .save(&frame)
            .expect("кадр записан");

        let piece = crop(&frame, &roi(10.0, 10.0, 40.0, 20.0)).expect("кроп вырезан");
        // Мелкий кроп увеличивается, но не выше предела апскейла: больше трёх —
        // уже артефакты вместо текста.
        assert!(
            piece.width() > 40 && piece.height() > 20,
            "кроп увеличен: {}×{}",
            piece.width(),
            piece.height()
        );
        let factor = piece.width() / 40;
        assert!(factor >= 1 && factor <= MAX_CROP_UPSCALE, "апскейл {factor}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn big_crop_is_left_as_is() {
        // Кроп не меньше рабочей стороны детектора увеличивать не нужно:
        // детектор и так уменьшает кадр до неё.
        let dir = std::env::temp_dir().join(format!("asisay-region-crop-c-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let frame = dir.join("s001.png");
        image::GrayImage::from_pixel(1200, 800, image::Luma([255]))
            .save(&frame)
            .expect("кадр записан");

        let piece = crop(&frame, &roi(0.0, 0.0, 1200.0, 800.0)).expect("кроп вырезан");
        assert_eq!(
            (piece.width(), piece.height()),
            (1200, 800),
            "крупный кроп как есть"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn date_is_iso_formatted() {
        let stamp = now_iso();
        assert_eq!(stamp.len(), 20, "дата в ISO-8601: {stamp}");
        assert!(stamp.ends_with('Z'), "время в UTC: {stamp}");
        assert_eq!(&stamp[4..5], "-");
        assert_eq!(&stamp[10..11], "T");
    }

    /// Каталог результата с одной сценой — как после прогона пайплайна.
    fn prepare(dir: &Path) {
        std::fs::create_dir_all(dir.join("frames")).expect("каталог кадров");
        std::fs::write(dir.join("frames/s001.png"), b"png").expect("кадр 1");
        crate::pipeline::write_scenes(
            dir,
            &[Scene {
                scene_id: 1,
                t_start: "00:00:00.000".into(),
                t_end: "00:00:10.000".into(),
                frame: "frames/s001.png".into(),
                ocr_text: "Машинный текст".into(),
                visual_desc: String::new(),
                utterances: Vec::new(),
                motion: "static".into(),
                hash: "0".into(),
                ..Default::default()
            }],
        )
        .expect("сцены записаны");
    }

    fn outcome() -> RegionOutcome {
        RegionOutcome {
            roi: roi(10.0, 10.0, 100.0, 50.0),
            text: "Ручной текст".into(),
            engine: ENGINE_LOCAL.into(),
            confidence: Some(0.95),
            created: "2026-12-07T00:00:00Z".into(),
        }
    }

    #[test]
    fn manual_result_is_saved_and_derived_layers_rebuilt() {
        let dir = std::env::temp_dir().join(format!("asisay-region-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let applied = apply(&dir, 1, &outcome(), &crate::pipeline::RunParams::default())
            .expect("ручной результат сохранён");

        let scenes = crate::pipeline::read_scenes(&dir).expect("сцены читаются");
        assert_eq!(scenes[0].ocr_regions.len(), 1, "результат записан в сцену");
        assert_eq!(scenes[0].ocr_regions[0].text, "Ручной текст");
        assert!(scenes[0].roi.is_some(), "выделение записано в сцену");
        // Машинный текст не затирается: он остаётся в записи сцены.
        assert_eq!(scenes[0].ocr_text, "Машинный текст");
        assert_eq!(applied.scene.scene_id, 1);

        // Производные слои пересобраны: видео заново не декодировалось.
        assert!(dir.join("representation.md").exists(), "представление собрано");
        assert!(dir.join("index.db").exists(), "индекс построен");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_recognition_replaces_the_previous_result() {
        let dir = std::env::temp_dir().join(format!("asisay-region-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);
        let params = crate::pipeline::RunParams::default();

        apply(&dir, 1, &outcome(), &params).expect("первый результат сохранён");
        let mut second = outcome();
        second.text = "Другой текст".into();
        apply(&dir, 1, &second, &params).expect("второй результат сохранён");

        let scenes = crate::pipeline::read_scenes(&dir).expect("сцены читаются");
        assert_eq!(scenes[0].ocr_regions.len(), 1, "результат один на сцену");
        assert_eq!(scenes[0].ocr_regions[0].text, "Другой текст");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_returns_the_machine_text() {
        let dir = std::env::temp_dir().join(format!("asisay-region-rollback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);
        let params = crate::pipeline::RunParams::default();

        apply(&dir, 1, &outcome(), &params).expect("ручной результат сохранён");
        rollback(&dir, 1, &params).expect("откат выполнен");

        let scenes = crate::pipeline::read_scenes(&dir).expect("сцены читаются");
        assert!(scenes[0].ocr_regions.is_empty(), "ручной результат убран");
        assert!(scenes[0].roi.is_none(), "выделение убрано");
        assert_eq!(scenes[0].ocr_text, "Машинный текст", "машинный текст на месте");
        assert_eq!(effective_text(&scenes[0]), "Машинный текст");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_scene_is_rejected() {
        let dir = std::env::temp_dir().join(format!("asisay-region-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let error = apply(&dir, 99, &outcome(), &crate::pipeline::RunParams::default())
            .expect_err("сцены нет");
        assert!(error.to_string().contains("сцена не найдена"), "{error}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
