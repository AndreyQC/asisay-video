//! Распознавание речи и диаризация (REQ-00006, REQ-00010).
//!
//! Транскрипт генерируется пайплайном: готового транскрипта записи нет.
//! Движок — `sherpa-onnx` (Whisper `large-v3-turbo` + диаризация в одном
//! прогоне). Язык фиксируется явно (`ru`), VAD обязателен, initial prompt
//! с терминами домена обязателен. Формат — собственная JSON-разметка.

use std::path::Path;

use asisay_video_format::Transcript;

use crate::PipelineError;

/// Параметры распознавания.
#[derive(Debug, Clone, PartialEq)]
pub struct AsrParams {
    /// Модель распознавания.
    pub model: String,
    /// Язык (`ru`).
    pub language: String,
    /// Initial prompt с терминами домена.
    pub initial_prompt: String,
    /// Диаризация обязательна (REQ-00010).
    pub diarize: bool,
}

impl Default for AsrParams {
    fn default() -> Self {
        Self {
            model: "large-v3-turbo".to_string(),
            language: "ru".to_string(),
            initial_prompt: String::new(),
            diarize: true,
        }
    }
}

/// Распознавание речи видеозаписи.
pub fn transcribe(_video: &Path, _params: &AsrParams) -> Result<Transcript, PipelineError> {
    Err(PipelineError::NotImplemented("транскрипция (REQ-00006)"))
}

/// Диаризация: расстановка спикеров по репликам.
pub fn diarize(_transcript: &mut Transcript, _params: &AsrParams) -> Result<(), PipelineError> {
    Err(PipelineError::NotImplemented("диаризация (REQ-00010)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_decisions() {
        let p = AsrParams::default();
        assert_eq!(p.model, "large-v3-turbo");
        assert_eq!(p.language, "ru");
        assert!(p.diarize, "диаризация обязательна в MVP");
    }
}
