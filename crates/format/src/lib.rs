//! Форматы производных артефактов представления.
//!
//! Требования: REQ-00006 (транскрипт в собственной JSON-разметке),
//! REQ-00007 (join «сцена → реплики», состав записи сцены),
//! REQ-00009 (версия пайплайна в метаданных), REQ-00010 (спикер у
//! каждой реплики), REQ-00015 (ручное распознавание текста в выделенном
//! фрагменте кадра: ROI, результаты и геометрия блоков), REQ-00017
//! (цветной кадр сцены по требованию: ссылка `frame_color`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Таймкод в виде `ЧЧ:ММ:СС.мс` — как в `scenes.jsonl` и
/// `transcript.json`.
pub type Timecode = String;

/// Реплика: интервал, спикер и текст.
///
/// Спикер обязателен (REQ-00010) — диаризация в MVP не опциональна.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Utterance {
    pub t_start: Timecode,
    pub t_end: Timecode,
    /// Идентификатор спикера (`S1`, `S2`, …), стабильный в пределах
    /// одной записи.
    pub speaker: String,
    pub text: String,
}

/// Транскрипт целиком — содержимое `transcript.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    pub utterances: Vec<Utterance>,
}

/// Прямоугольник выделения на кадре сцены (ROI) — пиксели исходного кадра.
///
/// Выделение одно на сцену и общее для двух задач: что написано в области и
/// что в ней показано (REQ-00015). В компактное представление не попадает.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Roi {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Roi {
    /// Пересекает ли прямоугольник блок текста (блок целиком внутри ROI).
    pub fn covers(&self, x: f32, y: f32, width: f32, height: f32) -> bool {
        let (rx, ry) = (self.x, self.y);
        let (rw, rh) = (self.width, self.height);
        x >= rx && y >= ry && x + width <= rx + rw && y + height <= ry + rh
    }
}

/// Результат распознавания текста в выделенной области (REQ-00015).
///
/// `engine` — чем получен текст: `paddleocr_rs_onnx` (локальный OCR кропа),
/// `qwen36:35b-a3b-fp8` (корпоративная модель как усиление) или `manual`
/// (введён вручную).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrRegion {
    /// Выделение, к которому относится результат.
    pub roi: Roi,
    pub text: String,
    pub engine: String,
    /// Уверенность движка; у ручного результата — `None`.
    #[serde(default)]
    pub confidence: Option<f32>,
    /// Дата получения результата (ISO-8601).
    pub created: String,
}

/// Блок текста, распознанный машиной, — с геометрией и уверенностью.
///
/// Раньше геометрия считалась движком OCR и отбрасывалась при записи сцены;
/// теперь блоки сохраняются, чтобы сопоставлять выделение с уже
/// распознанным текстом (REQ-00015).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    pub text: String,
    pub confidence: f32,
    /// Левая граница блока, пиксели кадра.
    pub x: f32,
    /// Верхняя граница блока, пиксели кадра.
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Запись сцены — одна строка `scenes.jsonl`.
///
/// Направление join'а «сцена → реплики»: описания принадлежат сцене
/// (REQ-00007), поэтому реплики вложены в сцену, а не наоборот.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub scene_id: u32,
    pub t_start: Timecode,
    pub t_end: Timecode,
    /// Путь к кадру относительно каталога представления: `frames/s042.png`.
    pub frame: String,
    /// Текст, распознанный на кадре (REQ-00005).
    pub ocr_text: String,
    /// Описание сцены (текстовая модель, локально).
    pub visual_desc: String,
    /// Привязанные реплики; пустой список — сцена без речи.
    #[serde(default)]
    pub utterances: Vec<Utterance>,
    /// Движение в кадре: `static` | `camera` | `scroll` | … (для будущих
    /// слоёв детекта).
    pub motion: String,
    /// Хеш кадра — для отслеживания пересборки слоёв (REQ-00009).
    pub hash: String,
    /// Выделенный фокус сцены (REQ-00015): общий для текста и описания.
    #[serde(default)]
    pub roi: Option<Roi>,
    /// Результаты ручного распознавания в выделенных областях (REQ-00015).
    #[serde(default)]
    pub ocr_regions: Vec<OcrRegion>,
    /// Машинные блоки OCR с геометрией (REQ-00015).
    #[serde(default)]
    pub ocr_blocks: Vec<TextBlock>,
    /// Ссылка на цветной кадр сцены (REQ-00017): `frames_color/s042.color.jpg`.
    ///
    /// Поле появляется только когда цветной кадр получен по требованию:
    /// сцена сама указывает на свой кадр, и видно, у какой сцены его нет.
    #[serde(default)]
    pub frame_color: Option<String>,
}

/// Метаданные представления: версия пайплайна и параметры моделей.
///
/// Читаются программно — по ним понятно, какими моделями и настройками
/// получен результат (REQ-00009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineMeta {
    pub pipeline_version: String,
    /// Модели и их версии: `asr` → `large-v3-turbo`, `ocr` → … .
    #[serde(default)]
    pub models: BTreeMap<String, String>,
    /// Параметры пайплайна: пороги детекта, модель описаний и пр.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    pub created_at: String,
}

/// Разбор таймкода `ЧЧ:ММ:СС.мс` в секунды.
pub fn parse_timecode(tc: &str) -> Result<f64, String> {
    let mut parts = tc.split(':');
    let hours: f64 = parts
        .next()
        .ok_or_else(|| format!("таймкод без часов: {tc}"))?
        .parse()
        .map_err(|_| format!("некорректные часы в таймкоде: {tc}"))?;
    let minutes: f64 = parts
        .next()
        .ok_or_else(|| format!("таймкод без минут: {tc}"))?
        .parse()
        .map_err(|_| format!("некорректные минуты в таймкоде: {tc}"))?;
    let seconds: f64 = parts
        .next()
        .ok_or_else(|| format!("таймкод без секунд: {tc}"))?
        .parse()
        .map_err(|_| format!("некорректные секунды в таймкоде: {tc}"))?;
    if parts.next().is_some() {
        return Err(format!("лишние части в таймкоде: {tc}"));
    }
    Ok(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// Форматирование секунд в таймкод `ЧЧ:ММ:СС.мс`.
pub fn format_timecode(seconds: f64) -> String {
    let total_ms = (seconds * 1000.0).round().max(0.0) as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    let s = total_s % 60;
    let m = (total_s / 60) % 60;
    let h = total_s / 3600;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecode_roundtrip() {
        let tc = "00:23:14.200";
        let secs = parse_timecode(tc).expect("таймкод разбирается");
        assert!((secs - 1394.2).abs() < 1e-6, "секунды: {secs}");
        assert_eq!(format_timecode(secs), tc);
    }

    #[test]
    fn timecode_rejects_garbage() {
        assert!(parse_timecode("23:14").is_err());
        assert!(parse_timecode("aa:bb:cc").is_err());
        assert!(parse_timecode("00:00:00.0:1").is_err());
    }

    #[test]
    fn scene_serialises_to_jsonl_shape() {
        let scene = Scene {
            scene_id: 42,
            t_start: "00:23:14.200".into(),
            t_end: "00:23:41.000".into(),
            frame: "frames/s042.png".into(),
            ocr_text: "Архитектура конвертера\nXLSX → CSV".into(),
            visual_desc: "Слайд презентации со схемой из четырёх блоков".into(),
            utterances: vec![Utterance {
                t_start: "00:23:16.000".into(),
                t_end: "00:23:24.500".into(),
                speaker: "S1".into(),
                text: "и дальше мы передаём в CSV-конвертер".into(),
            }],
            motion: "static".into(),
            hash: "9f2a".into(),
            ..Default::default()
        };
        let line = serde_json::to_string(&scene).expect("сериализуется");
        assert!(line.contains("\"scene_id\":42"));
        assert!(line.contains("\"speaker\":\"S1\""));
        let back: Scene = serde_json::from_str(&line).expect("десериализуется");
        assert_eq!(back, scene);
    }

    #[test]
    fn scene_without_utterances_keeps_empty_list() {
        let scene = Scene {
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
        };
        let line = serde_json::to_string(&scene).expect("сериализуется");
        assert!(line.contains("\"utterances\":[]"));
    }

    #[test]
    fn scene_reads_artifact_written_before_roi_fields() {
        // Артефакт, записанный до REQ-00015: новых полей нет — чтение не
        // падает, данные не теряются.
        let legacy = r#"{
            "scene_id": 7,
            "t_start": "00:10:00.000",
            "t_end": "00:10:12.500",
            "frame": "frames/s007.png",
            "ocr_text": "Заголовок слайда",
            "visual_desc": "Слайд с таблицей",
            "utterances": [
                {"t_start": "00:10:01.000", "t_end": "00:10:03.000", "speaker": "S1", "text": "здесь говорит спикер"}
            ],
            "motion": "static",
            "hash": "ab12"
        }"#;
        let scene: Scene = serde_json::from_str(legacy).expect("старый артефакт читается");
        assert_eq!(scene.scene_id, 7);
        assert_eq!(scene.ocr_text, "Заголовок слайда");
        assert_eq!(scene.utterances.len(), 1);
        assert!(scene.roi.is_none());
        assert!(scene.ocr_regions.is_empty());
        assert!(scene.ocr_blocks.is_empty());
        // Цветного кадра у сцены нет: поле появилось позже, в REQ-00017.
        assert!(scene.frame_color.is_none());
    }

    #[test]
    fn scene_carries_roi_regions_and_blocks() {
        let roi = Roi {
            x: 100.0,
            y: 200.0,
            width: 400.0,
            height: 120.0,
        };
        let scene = Scene {
            scene_id: 42,
            t_start: "00:23:14.200".into(),
            t_end: "00:23:41.000".into(),
            frame: "frames/s042.png".into(),
            ocr_text: "Создать\nБыстрая".into(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "9f2a".into(),
            roi: Some(roi),
            ocr_regions: vec![OcrRegion {
                roi,
                text: "Создать отчёт".into(),
                engine: "paddleocr_rs_onnx".into(),
                confidence: Some(0.87),
                created: "2026-12-04T16:00:00Z".into(),
            }],
            ocr_blocks: vec![TextBlock {
                text: "Создать".into(),
                confidence: 0.91,
                x: 110.0,
                y: 210.0,
                width: 120.0,
                height: 30.0,
            }],
            frame_color: None,
        };
        let line = serde_json::to_string(&scene).expect("сериализуется");
        assert!(line.contains("\"roi\""));
        assert!(line.contains("\"ocr_regions\""));
        assert!(line.contains("\"ocr_blocks\""));
        let back: Scene = serde_json::from_str(&line).expect("десериализуется");
        assert_eq!(back.roi, Some(roi));
        assert_eq!(back.ocr_regions.len(), 1);
        assert_eq!(back.ocr_blocks.len(), 1);
    }

    #[test]
    fn scene_carries_color_frame() {
        // Сцена указывает на свой цветной кадр (REQ-00017): ссылка
        // относительная, расширение — по выбранному формату.
        let scene = Scene {
            scene_id: 42,
            t_start: "00:23:14.200".into(),
            t_end: "00:23:41.000".into(),
            frame: "frames/s042.png".into(),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "9f2a".into(),
            frame_color: Some("frames_color/s042.color.jpg".into()),
            ..Default::default()
        };
        let line = serde_json::to_string(&scene).expect("сериализуется");
        assert!(line.contains("\"frame_color\":\"frames_color/s042.color.jpg\""));
        let back: Scene = serde_json::from_str(&line).expect("десериализуется");
        assert_eq!(back.frame_color.as_deref(), Some("frames_color/s042.color.jpg"));
    }

    #[test]
    fn roi_covers_only_fully_contained_blocks() {
        let roi = Roi {
            x: 100.0,
            y: 100.0,
            width: 200.0,
            height: 100.0,
        };
        // Блок целиком внутри выделения.
        assert!(roi.covers(120.0, 120.0, 50.0, 20.0));
        // Блок выходит за границу выделения — не перекрыт целиком.
        assert!(!roi.covers(120.0, 120.0, 250.0, 20.0));
        // Блок левее и выше.
        assert!(!roi.covers(10.0, 10.0, 20.0, 20.0));
    }
}
