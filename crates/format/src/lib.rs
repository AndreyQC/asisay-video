//! Форматы производных артефактов представления.
//!
//! Требования: REQ-00006 (транскрипт в собственной JSON-разметке),
//! REQ-00007 (join «сцена → реплики», состав записи сцены),
//! REQ-00009 (версия пайплайна в метаданных), REQ-00010 (спикер у
//! каждой реплики).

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

/// Запись сцены — одна строка `scenes.jsonl`.
///
/// Направление join'а «сцена → реплики»: описания принадлежат сцене
/// (REQ-00007), поэтому реплики вложены в сцену, а не наоборот.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
        };
        let line = serde_json::to_string(&scene).expect("сериализуется");
        assert!(line.contains("\"utterances\":[]"));
    }
}
