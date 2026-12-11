//! Извлечение кадров сцен и OCR (REQ-00005).
//!
//! Кадр извлекается через FFmpeg в полном разрешении записи и
//! апскейлится 2–3× (`lanczos`), переводится в grayscale; тёмные темы
//! инвертируются, бинаризация мягкая — субпиксельное сглаживание её
//! ломает. OCR выполняется локально на Rust-крейтах и питает текстовую
//! модель; Vision нужен только для графики.
//!
//! Декод — общий инструмент FFmpeg (`crate::scene::FfmpegTools`): тот же
//! бинарь, что и в детекте сцен, — лишних зависимостей в рантайме нет.
//!
//! Цветной кадр сцены ([`color`], REQ-00017) — отдельный артефакт: он
//! снимается по требованию и OCR-путь не меняет.

pub mod color;
pub mod extract;
pub mod ocr;
pub mod prep;

use std::path::{Path, PathBuf};

use crate::PipelineError;

/// Параметры извлечения кадра и OCR.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameParams {
    /// Коэффициент апскейла (2–3).
    pub upscale: u32,
    /// Мягкая бинаризация кадра.
    pub binarize: bool,
    /// Ширина переходной зоны бинаризации (в уровнях яркости).
    ///
    /// Зона широкая: после апскейла `lanczos` штрих размазан по многим
    /// уровням, и узкий переход превращает его в «пунктир» — OCR читает
    /// «Protection» как «Pictection». Замер на эталонной записи: зона 12 →
    /// 64 % блоков совпало с эталоном, 128 → 78 %, при 13 контрольных
    /// подписях 12 → 7 из 13, 128 → 13 из 13.
    pub binarize_softness: u8,
    /// Радиус окна локальной статистики для порога (0 — от размера кадра).
    pub binarize_radius: u32,
    /// Коэффициент Сауволы: меньше — чернила выделяются агрессивнее.
    pub binarize_k: f64,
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
            binarize: true,
            binarize_softness: 128,
            binarize_radius: 0,
            binarize_k: prep::SAUVOLA_K,
            invert_dark: true,
            ocr_engine: "paddleocr_rs_onnx",
            language: "ru",
        }
    }
}

/// Извлечение кадра сцены в файл PNG.
///
/// `index` — номер кадра в исходном видео; `fps` — частота кадров записи;
/// `scene_id` — идентификатор сцены: имя файла привязано к нему, а не к
/// позиции сцены в списке (REQ-00020).
pub fn extract_frame(
    video: &Path,
    index: u64,
    scene_id: u32,
    fps: f64,
    width: u32,
    height: u32,
    out_dir: &Path,
    tools: &crate::scene::FfmpegTools,
    params: &FrameParams,
) -> Result<PathBuf, PipelineError> {
    let mut paths = extract::extract_scene_frames(
        video,
        &[scene_id],
        &[index],
        fps,
        width,
        height,
        out_dir,
        tools,
        params,
    )?;
    Ok(paths.remove(0))
}

/// Распознавание текста на кадре.
///
/// Движок выбирается владельцем (см. handoff): пока решение не принято,
/// слой честно сообщает об этом, а не пишет пустой текст.
pub fn ocr(frame: &Path, params: &FrameParams) -> Result<String, PipelineError> {
    let _ = (frame, params);
    Err(PipelineError::Invalid(format!(
        "OCR-движок «{}» не подключён: требуется решение владельца \
         (paddleocr_rs_onnx | oar-ocr | ocr) и локальные модели",
        params.ocr_engine
    )))
}

/// Распознать текст на кадре движком `paddleocr_rs_onnx`.
///
/// Возвращает блоки с их положением — из них собирается текст сцены.
pub fn recognize_blocks(
    engine: &paddleocr_rs_onnx::OcrEngine,
    frame: &Path,
) -> Result<Vec<ocr::TextBlock>, PipelineError> {
    ocr::recognize(engine, frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_params_match_analysis() {
        let p = FrameParams::default();
        assert_eq!(p.upscale, 3);
        assert!(p.binarize);
        assert!(p.invert_dark);
        assert_eq!(p.language, "ru");
    }

    #[test]
    fn ocr_without_engine_reports_the_decision() {
        let err = ocr(Path::new("frames/s001.png"), &FrameParams::default())
            .expect_err("движок не подключён");
        assert!(err.to_string().contains("paddleocr_rs_onnx"));
    }
}
