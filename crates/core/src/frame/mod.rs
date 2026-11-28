//! Извлечение кадров сцен и OCR (REQ-00005).
//!
//! Кадр извлекается через FFmpeg и апскейлится 2–3× (`lanczos`), переводится
//! в grayscale; тёмные темы инвертируются, бинаризация мягкая —
//! субпиксельное сглаживание её ломает. OCR выполняется локально на
//! Rust-крейтах и питает текстовую модель; Vision нужен только для графики.

use std::path::{Path, PathBuf};

use asisay_video_format::Scene;

use crate::PipelineError;

/// Параметры извлечения кадра и OCR.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameParams {
    /// Коэффициент апскейла (2–3).
    pub upscale: u32,
    /// Инвертировать изображение (тёмные темы).
    pub invert_dark: bool,
    /// Движок OCR: `oar-ocr` | `paddleocr_rs_onnx` | `ocr`.
    pub ocr_engine: &'static str,
    /// Язык распознавания.
    pub language: &'static str,
}

impl Default for FrameParams {
    fn default() -> Self {
        Self {
            upscale: 3,
            invert_dark: true,
            ocr_engine: "paddleocr_rs_onnx",
            language: "ru",
        }
    }
}

/// Извлечение кадра сцены в файл PNG.
pub fn extract_frame(
    _video: &Path,
    _scene: &Scene,
    _params: &FrameParams,
) -> Result<PathBuf, PipelineError> {
    Err(PipelineError::NotImplemented(
        "извлечение кадров (REQ-00005)",
    ))
}

/// Распознавание текста на кадре.
pub fn ocr(_frame: &Path, _params: &FrameParams) -> Result<String, PipelineError> {
    Err(PipelineError::NotImplemented("OCR (REQ-00005)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_params_match_analysis() {
        let p = FrameParams::default();
        assert_eq!(p.upscale, 3);
        assert!(p.invert_dark);
        assert_eq!(p.language, "ru");
    }
}
