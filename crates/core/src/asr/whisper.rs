//! Распознавание речи: Whisper через `sherpa-onnx` (REQ-00006).
//!
//! Язык и задача задаются явно (`ru`, `transcribe`) — ухода в английский и
//! транслитерации быть не должно.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineWhisperModelConfig};

use crate::PipelineError;

use super::models::AsrModels;
use super::vad::SpeechChunk;
use super::AsrParams;

/// Распознать все куски речи.
///
/// Куски независимы, поэтому распознавание идёт параллельно по потокам:
/// внутри ONNX Runtime потоки тоже используются, поэтому их число делится
/// между кусками, чтобы не перегружать ядра.
///
/// `sink` — необязательный колбэк прогресса: по нему UI показывает, сколько
/// кусков речи уже распознано (REQ-00002).
pub fn recognize_all(
    chunks: &[SpeechChunk],
    params: &AsrParams,
    models: &AsrModels,
    sink: Option<&crate::progress::ProgressSink>,
) -> Result<Vec<String>, PipelineError> {
    if chunks.is_empty() {
        return Ok(Vec::new());
    }

    let workers = (params.num_threads.clamp(1, 4) as usize).min(chunks.len());
    let onnx_threads = (params.num_threads / workers as i32).max(1);
    let recognizer = build_recognizer(params, models, onnx_threads)?;

    let results: Mutex<Vec<Option<String>>> = Mutex::new((0..chunks.len()).map(|_| None).collect());
    let errors: Mutex<Vec<PipelineError>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    // Счётчик распознанных кусков — по нему UI показывает ход ASR.
    let done = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= chunks.len() {
                        break;
                    }
                    match recognize_one(
                        &recognizer,
                        &chunks[index],
                        params.max_tokens_per_second,
                    ) {
                        Ok(text) => {
                            results.lock().expect("счётчик результатов")[index] = Some(text);
                            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                            if let Some(sink) = sink {
                                crate::progress::emit(
                                    sink,
                                    crate::progress::Progress::step(
                                        crate::Stage::Asr,
                                        finished,
                                        chunks.len(),
                                        "распознавание речи",
                                    ),
                                );
                            }
                        }
                        Err(error) => {
                            errors.lock().expect("счётчик ошибок").push(error);
                        }
                    }
                }
            });
        }
    });

    if let Some(error) = errors.into_inner().expect("счётчик ошибок").into_iter().next() {
        return Err(error);
    }

    Ok(results
        .into_inner()
        .expect("счётчик результатов")
        .into_iter()
        .map(|text| text.unwrap_or_default())
        .collect())
}

/// Создать распознаватель Whisper.
fn build_recognizer(
    params: &AsrParams,
    models: &AsrModels,
    num_threads: i32,
) -> Result<OfflineRecognizer, PipelineError> {
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.whisper = OfflineWhisperModelConfig {
        encoder: Some(models.whisper_encoder.display().to_string()),
        decoder: Some(models.whisper_decoder.display().to_string()),
        language: Some(params.language.clone()),
        task: Some(params.task.clone()),
        tail_paddings: params.whisper_tail_paddings,
        enable_token_timestamps: false,
        enable_segment_timestamps: false,
    };
    config.model_config.tokens = Some(models.tokens.display().to_string());
    config.model_config.num_threads = num_threads;
    config.model_config.provider = Some("cpu".to_string());
    config.feat_config.sample_rate = super::SAMPLE_RATE;
    config.feat_config.feature_dim = 80;

    OfflineRecognizer::create(&config).ok_or_else(|| {
        PipelineError::Invalid(format!(
            "не удалось загрузить модель Whisper: {}",
            models.whisper_encoder.display()
        ))
    })
}

/// Распознать один кусок речи.
fn recognize_one(
    recognizer: &OfflineRecognizer,
    chunk: &SpeechChunk,
    max_tokens_per_second: i32,
) -> Result<String, PipelineError> {
    let stream = recognizer.create_stream();
    // Лимит токенов по умолчанию — 6 в секунду речи: на русском этого мало,
    // текст обрывается на середине фразы.
    stream.set_option("max_tokens_per_second", &max_tokens_per_second.to_string());
    stream.accept_waveform(super::SAMPLE_RATE, &chunk.samples);
    recognizer.decode(&stream);
    let text = stream
        .get_result()
        .map(|result| result.text)
        .unwrap_or_default();
    Ok(clean_text(&text))
}

/// Привести текст к одной строке без лишних пробелов.
fn clean_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(ch);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_squeezed_to_single_line() {
        assert_eq!(clean_text("  привет   мир \n"), "привет мир");
        assert_eq!(clean_text(""), "");
    }
}
