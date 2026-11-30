//! Пути к моделям ASR и диаризации (REQ-00006, REQ-00010).
//!
//! Модели локальные: пайплайн не ходит в сеть (REQ-00011). Каталог —
//! `ASISAY_ASR_MODELS`, по умолчанию `models/asr`; скачивание —
//! `scripts/fetch_asr_models.ps1`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::PipelineError;

/// Модели, нужные слою ASR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrModels {
    /// Энкодер Whisper.
    pub whisper_encoder: PathBuf,
    /// Декодер Whisper.
    pub whisper_decoder: PathBuf,
    /// Словарь токенов Whisper.
    pub tokens: PathBuf,
    /// Модель VAD (silero).
    pub vad: PathBuf,
    /// Модель эмбеддингов спикера (3D-Speaker).
    pub speaker: PathBuf,
}

/// Каталог моделей: `ASISAY_ASR_MODELS` или `models/asr`.
pub fn models_dir() -> PathBuf {
    std::env::var_os("ASISAY_ASR_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("models/asr"))
}

/// Проверить наличие моделей и собрать пути к ним.
///
/// Ищет файлы по назначению, а не по точному имени: раскладка архива
/// sherpa-onnx менялась между версиями.
pub fn ensure_models(dir: &Path) -> Result<AsrModels, PipelineError> {
    let mut files = Vec::new();
    collect(dir, 3, &mut files);

    let encoder = pick(&files, &["encoder"], ".onnx");
    let decoder = pick(&files, &["decoder"], ".onnx");
    let tokens = files
        .iter()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("tokens.txt"))
        })
        .cloned();
    let vad = pick(&files, &["silero_vad"], ".onnx");
    let speaker = pick(&files, &["3dspeaker", "speaker"], ".onnx");

    let mut missing = Vec::new();
    if encoder.is_none() {
        missing.push("encoder*.onnx (Whisper)");
    }
    if decoder.is_none() {
        missing.push("decoder*.onnx (Whisper)");
    }
    if tokens.is_none() {
        missing.push("tokens.txt (Whisper)");
    }
    if vad.is_none() {
        missing.push("silero_vad*.onnx (VAD)");
    }
    if speaker.is_none() {
        missing.push("3dspeaker*.onnx (спикер)");
    }
    if !missing.is_empty() {
        return Err(PipelineError::Invalid(format!(
            "в каталоге моделей {} не хватает: {}. Скачать: pwsh scripts/fetch_asr_models.ps1",
            dir.display(),
            missing.join(", ")
        )));
    }

    Ok(AsrModels {
        whisper_encoder: encoder.expect("проверено выше"),
        whisper_decoder: decoder.expect("проверено выше"),
        tokens: tokens.expect("проверено выше"),
        vad: vad.expect("проверено выше"),
        speaker: speaker.expect("проверено выше"),
    })
}

/// Найти файл по подстроке имени и расширению.
///
/// При нескольких совпадениях предпочтение отдаётся варианту `int8` — он
/// меньше и быстрее; если `int8` нет, берётся первый найденный.
fn pick(files: &[PathBuf], patterns: &[&str], extension: &str) -> Option<PathBuf> {
    let matches: Vec<&PathBuf> = files
        .iter()
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            let lower = name.to_lowercase();
            lower.ends_with(extension) && patterns.iter().any(|p| lower.contains(p))
        })
        .collect();
    matches
        .iter()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("int8"))
        })
        .or_else(|| matches.first())
        .map(|p| (*p).clone())
}

/// Собрать список файлов в каталоге (до заданной глубины).
fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, depth - 1, out);
        } else {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_models_are_reported_with_names() {
        let dir = std::env::temp_dir().join(format!("asisay-asr-models-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let err = ensure_models(&dir).expect_err("моделей нет");
        let message = err.to_string();
        assert!(message.contains("encoder*.onnx"), "{message}");
        assert!(message.contains("silero_vad*.onnx"), "{message}");
        assert!(message.contains("fetch_asr_models.ps1"), "{message}");
        let _ = fs::remove_dir_all(&dir);
    }
}
