//! Детекция речи: silero VAD (REQ-00006).
//!
//! VAD обязателен: без него модель галлюцинирует в тишине, а таймкоды
//! плывут. Пауза ≥ 0,6 с разрывает реплику — в паузах не должно быть
//! выдуманных реплик.

use std::path::Path;

use sherpa_onnx::{SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};

use crate::PipelineError;

use super::AsrParams;

/// Куски длиннее этого порога режутся: `sherpa-onnx` обрабатывает для
/// Whisper не больше 30 секунд за раз, остальное отбрасывает.
const MAX_CHUNK_SECONDS: f32 = 28.0;

/// Куск речи: начало в аудио и сами отсчёты.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechChunk {
    /// Начало куска в отсчётах от начала аудио.
    pub start: usize,
    /// Отсчёты речи.
    pub samples: Vec<f32>,
}

/// Разметить речь на куски.
pub fn segments(
    samples: &[f32],
    params: &AsrParams,
    vad_model: &Path,
) -> Result<Vec<SpeechChunk>, PipelineError> {
    if samples.is_empty() {
        return Ok(Vec::new());
    }

    let mut config = VadModelConfig::default();
    config.sample_rate = super::SAMPLE_RATE;
    config.num_threads = params.num_threads;
    config.silero_vad = SileroVadModelConfig {
        model: Some(vad_model.display().to_string()),
        threshold: params.vad_threshold,
        min_silence_duration: params.vad_min_silence_ms / 1000.0,
        min_speech_duration: params.vad_min_speech_ms / 1000.0,
        // Окно silero для 16 кГц — 512 отсчётов.
        window_size: 512,
        max_speech_duration: params.vad_max_speech_s,
    };

    let vad = VoiceActivityDetector::create(&config, 10.0).ok_or_else(|| {
        PipelineError::Invalid(format!(
            "не удалось создать VAD из модели {}",
            vad_model.display()
        ))
    })?;

    // Подача потоком: внутренний буфер VAD рассчитан на несколько секунд,
    // поэтому всё аудио разом в него не влезает (он переполняется и
    // теряет границы сегментов). Кусок — одна секунда; готовые сегменты
    // забираем сразу, чтобы буфер не копился.
    let chunk = super::SAMPLE_RATE as usize;
    let mut chunks: Vec<SpeechChunk> = Vec::new();
    for part in samples.chunks(chunk) {
        vad.accept_waveform(part);
        drain(&vad, samples, &mut chunks, params);
    }
    vad.flush();
    drain(&vad, samples, &mut chunks, params);

    Ok(chunks)
}

/// Забрать готовые сегменты из очереди VAD.
fn drain(
    vad: &VoiceActivityDetector,
    samples: &[f32],
    chunks: &mut Vec<SpeechChunk>,
    params: &AsrParams,
) {
    while let Some(segment) = vad.front() {
        let start = segment.start().max(0) as usize;
        let len = segment.n().max(0) as usize;
        let end = start.saturating_add(len).min(samples.len());
        let start = start.min(end);
        if end > start {
            push_chunk(samples, start, end, chunks, params);
        }
        vad.pop();
    }
}

/// Добавить кусок, при необходимости разбив его на части не длиннее
/// лимита реплики.
///
/// Лимит реплики — это и ограничение Whisper (`sherpa-onnx` обрабатывает не
/// больше 30 секунд), и граница для диаризации: спикер реплики определяется
/// большинством голосов её окон, поэтому длинная реплика с двумя
/// говорящими получила бы одного спикера на весь кусок.
fn push_chunk(
    samples: &[f32],
    start: usize,
    end: usize,
    chunks: &mut Vec<SpeechChunk>,
    params: &AsrParams,
) {
    let limit = ((params.vad_max_speech_s.min(MAX_CHUNK_SECONDS) * super::SAMPLE_RATE as f32) as usize)
        .max(1);
    if end - start <= limit {
        chunks.push(SpeechChunk {
            start,
            samples: samples[start..end].to_vec(),
        });
        return;
    }
    let mut offset = start;
    while offset < end {
        let stop = (offset + limit).min(end);
        chunks.push(SpeechChunk {
            start: offset,
            samples: samples[offset..stop].to_vec(),
        });
        offset = stop;
    }
}
