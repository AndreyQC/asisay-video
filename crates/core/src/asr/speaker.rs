//! Диаризация: эмбеддинги голоса и кластеризация (REQ-00010).
//!
//! Диаризация обязательна в MVP: у каждой реплики должен быть спикер.
//! Реализация — путь из разбора §6.4: эмбеддинги спикера из `sherpa-onnx`
//! плюс собственная кластеризация на Rust.
//!
//! Эмбеддинг считается по окнам аудио (окно 1,5 с, шаг 0,75 с): внутри
//! длинного куска речи голос может смениться, и по одному эмбеддингу на
//! куск смена не видна. Спикер куска — большинство голосов его окон.
//!
//! Идентификатор спикера стабилен в пределах записи и не зависит от длины
//! реплики: кластеры нумеруются по порядку первого появления.

use std::collections::HashMap;
use std::path::Path;

use asisay_video_format::format_timecode;
use serde_json::json;
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};

use crate::PipelineError;

use super::cluster::{cluster, cosine};
use super::models::AsrModels;
use super::vad::SpeechChunk;
use super::AsrParams;

/// Окно аудио, из которого считается эмбеддинг голоса.
struct Window {
    /// Индекс куска, которому принадлежит окно.
    chunk: usize,
    /// Начало окна внутри куска, в отсчётах.
    offset: usize,
    /// Отсчёты окна.
    samples: Vec<f32>,
}

/// Проставить спикеров кускам речи.
///
/// Возвращает по одному идентификатору (`S1`, `S2`, …) на кусок, в том же
/// порядке, что и куски.
pub fn assign(
    chunks: &[SpeechChunk],
    params: &AsrParams,
    models: &AsrModels,
) -> Result<Vec<String>, PipelineError> {
    if chunks.is_empty() {
        return Ok(Vec::new());
    }

    let windows = build_windows(chunks, params);
    if windows.is_empty() {
        // Речь короче окна эмбеддинга — голос не определить, но поле
        // `speaker` обязано быть заполнено (REQ-00010).
        return Ok(vec![default_speaker(); chunks.len()]);
    }

    let embeddings = compute_embeddings(&windows, params, models)?;
    if let Some(path) = params.speaker_dump_embeddings.as_deref() {
        dump_embeddings(
            path,
            chunks,
            &windows,
            &embeddings,
            params,
            &models.speaker.display().to_string(),
        )?;
    }
    let chunk_of_window: Vec<usize> = windows.iter().map(|window| window.chunk).collect();
    Ok(assign_from_embeddings(
        &embeddings,
        &chunk_of_window,
        chunks.len(),
        params,
    ))
}

/// Проставить спикеров кускам по готовым эмбеддингам окон.
///
/// Тот же путь, что и `assign`, но без распознавания речи: на вход —
/// эмбеддинги окон и номера кусков. Используется для разбора дампа
/// (`--dump-embeddings`): правка кластеризации проверяется за секунды, без
/// повторного прогона ASR.
pub fn assign_from_embeddings(
    embeddings: &[Option<Vec<f32>>],
    chunk_of_window: &[usize],
    chunk_count: usize,
    params: &AsrParams,
) -> Vec<String> {
    let mut labels = cluster(embeddings, params);
    limit_speakers(embeddings, &mut labels, params);
    speakers_by_chunk(chunk_count, chunk_of_window, &labels)
}

/// Выгрузить эмбеддинги окон и куски речи в JSON.
///
/// Задача 20261129_653: разделение голосов на длинной записи проверяется
/// сейчас только полным прогоном ASR (≈20–25 мин на эталонной записи).
/// С дампом кластеризация пересчитывается офлайн за секунды: меняются порог,
/// отсечение выбросов и вес коротких окон — прогон не повторяется.
///
/// Формат: `params` (пороги кластеризации), `chunks` (куски речи с
/// таймкодами), `windows` (окно → кусок, таймкод окна, вектор).
fn dump_embeddings(
    path: &Path,
    chunks: &[SpeechChunk],
    windows: &[Window],
    embeddings: &[Option<Vec<f32>>],
    params: &AsrParams,
    model: &str,
) -> Result<(), PipelineError> {
    let rate = super::SAMPLE_RATE as f64;
    let chunk_values: Vec<_> = chunks
        .iter()
        .enumerate()
        .map(|(i, chunk)| {
            let start = chunk.start as f64 / rate;
            let end = (chunk.start + chunk.samples.len()) as f64 / rate;
            json!({
                "i": i,
                "t_start": format_timecode(start),
                "t_end": format_timecode(end),
            })
        })
        .collect();

    let window_values: Vec<_> = windows
        .iter()
        .zip(embeddings.iter())
        .enumerate()
        .map(|(i, (window, embedding))| {
            let start = chunks
                .get(window.chunk)
                .map(|chunk| (chunk.start + window.offset) as f64 / rate)
                .unwrap_or(0.0);
            json!({
                "i": i,
                "chunk": window.chunk,
                "t_start": format_timecode(start),
                "vec": embedding,
            })
        })
        .collect();

    let dump = json!({
        "model": model,
        "sample_rate": super::SAMPLE_RATE,
        "params": {
            "window_s": params.speaker_window_s,
            "hop_s": params.speaker_hop_s,
            "threshold": params.speaker_threshold,
            "max_speakers": params.max_speakers,
        },
        "chunks": chunk_values,
        "windows": window_values,
    });

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| {
                PipelineError::Io(format!("не удалось создать каталог для дампа: {err}"))
            })?;
        }
    }
    let text = serde_json::to_string(&dump)
        .map_err(|err| PipelineError::Io(format!("не удалось подготовить дамп: {err}")))?;
    std::fs::write(path, text)
        .map_err(|err| PipelineError::Io(format!("не удалось записать дамп эмбеддингов: {err}")))?;
    Ok(())
}

/// Спикер по умолчанию, когда голос определить не удалось.
fn default_speaker() -> String {
    "S1".to_string()
}

/// Разбить куски на окна для эмбеддингов.
fn build_windows(chunks: &[SpeechChunk], params: &AsrParams) -> Vec<Window> {
    let rate = super::SAMPLE_RATE as usize;
    let window = ((params.speaker_window_s * rate as f32) as usize).max(1);
    let hop = ((params.speaker_hop_s * rate as f32) as usize).max(1);
    // Короче четверти секунды голос не определяется — окно не делаем.
    let min_window = rate / 4;

    let mut windows = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let len = chunk.samples.len();
        if len < min_window {
            continue;
        }
        if len <= window {
            windows.push(Window {
                chunk: index,
                offset: 0,
                samples: chunk.samples.clone(),
            });
            continue;
        }
        let mut start = 0usize;
        while start < len {
            let end = (start + window).min(len);
            if end - start < min_window && start > 0 {
                break;
            }
            windows.push(Window {
                chunk: index,
                offset: start,
                samples: chunk.samples[start..end].to_vec(),
            });
            if end == len {
                break;
            }
            start += hop;
        }
    }
    windows
}

/// Посчитать эмбеддинги окон.
fn compute_embeddings(
    windows: &[Window],
    params: &AsrParams,
    models: &AsrModels,
) -> Result<Vec<Option<Vec<f32>>>, PipelineError> {
    let config = SpeakerEmbeddingExtractorConfig {
        model: Some(models.speaker.display().to_string()),
        num_threads: params.num_threads,
        debug: false,
        provider: Some("cpu".to_string()),
    };
    let extractor = SpeakerEmbeddingExtractor::create(&config).ok_or_else(|| {
        PipelineError::Invalid(format!(
            "не удалось загрузить модель эмбеддингов спикера: {}",
            models.speaker.display()
        ))
    })?;

    let mut embeddings = Vec::with_capacity(windows.len());
    for window in windows {
        let stream = extractor.create_stream().ok_or_else(|| {
            PipelineError::Io("не удалось создать поток эмбеддинга спикера".into())
        })?;
        stream.accept_waveform(super::SAMPLE_RATE, &window.samples);
        stream.input_finished();
        let embedding = if extractor.is_ready(&stream) {
            extractor
                .compute(&stream)
                .map(|value| normalize(&value))
                .filter(|value| value.iter().any(|v| v.is_finite()))
        } else {
            None
        };
        embeddings.push(embedding);
    }
    Ok(embeddings)
}


/// Кластеризация эмбеддингов — в модуле `cluster`: там же матрица сходств,
/// которая снимает кубическую сложность перебора пар (задача 20261202_746).
/// Здесь осталось то, что относится к речи: куски, окна, эмбеддинги.
///
/// Ограничить число спикеров после кластеризации.
///
/// Кластеры сливаются только по порогу сходства; лимит `max_speakers`
/// применяется к результату: пока спикеров больше лимита, самый малый
/// поглощается ближайшим к нему (по косинусу сумм векторов).
///
/// Раньше лимит участвовал в самом слиянии (`cluster`): пока живых кластеров
/// было больше лимита, слияние шло независимо от сходства. На эталонной
/// записи 2199 окон стягивались в один кластер — 99,7 % реплик у одного
/// спикера (задача 20261129_653).
fn limit_speakers(
    embeddings: &[Option<Vec<f32>>],
    labels: &mut [Option<usize>],
    params: &AsrParams,
) {
    let limit = params.max_speakers.max(1);

    // Суммы векторов и размеры кластеров.
    let mut sums: Vec<Vec<f32>> = Vec::new();
    let mut sizes: Vec<usize> = Vec::new();
    for (embedding, label) in embeddings.iter().zip(labels.iter()) {
        let (Some(vector), Some(cluster)) = (embedding, label) else {
            continue;
        };
        if sums.len() <= *cluster {
            sums.resize_with(cluster + 1, Vec::new);
            sizes.resize(cluster + 1, 0);
        }
        if sums[*cluster].is_empty() {
            sums[*cluster] = vec![0.0; vector.len()];
        }
        for (index, value) in vector.iter().enumerate() {
            sums[*cluster][index] += value;
        }
        sizes[*cluster] += 1;
    }

    let mut alive: Vec<usize> = (0..sums.len()).filter(|&cluster| sizes[cluster] > 0).collect();
    while alive.len() > limit {
        let Some(&smallest) = alive.iter().min_by_key(|&&cluster| sizes[cluster]) else {
            break;
        };
        let mut best: Option<(f32, usize)> = None;
        for &other in &alive {
            if other == smallest {
                continue;
            }
            let score = cosine(&sums[smallest], &sums[other]);
            if best.map(|(current, _)| score > current).unwrap_or(true) {
                best = Some((score, other));
            }
        }
        let Some((_, target)) = best else { break };
        for label in labels.iter_mut() {
            if *label == Some(smallest) {
                *label = Some(target);
            }
        }
        sizes[target] += sizes[smallest];
        sizes[smallest] = 0;
        alive.retain(|&cluster| cluster != smallest);
    }
}

/// Спикер куска — большинство голосов его окон.
///
/// Номера спикеров назначаются по порядку первого появления среди самих
/// реплик: кластер, который не выиграл ни одной реплики, номера не
/// получает — иначе в нумерации были бы пропуски.
fn speakers_by_chunk(
    chunk_count: usize,
    chunk_of_window: &[usize],
    labels: &[Option<usize>],
) -> Vec<String> {
    let mut votes: Vec<Vec<(usize, usize)>> = vec![Vec::new(); chunk_count];
    for (chunk, label) in chunk_of_window.iter().zip(labels.iter()) {
        let Some(cluster) = label else { continue };
        let counts = &mut votes[*chunk];
        match counts.iter_mut().find(|(id, _)| *id == *cluster) {
            Some((_, count)) => *count += 1,
            None => counts.push((*cluster, 1)),
        }
    }

    let mut winners: Vec<Option<usize>> = Vec::with_capacity(chunk_count);
    for counts in votes {
        winners.push(
            counts
                .iter()
                .max_by_key(|(_, count)| *count)
                .map(|(id, _)| *id),
        );
    }

    let mut numbers: HashMap<usize, usize> = HashMap::new();
    for cluster in winners.iter().flatten() {
        let next = numbers.len();
        numbers.entry(*cluster).or_insert(next);
    }

    winners
        .iter()
        .map(|winner| match winner {
            Some(cluster) => format!("S{}", numbers[cluster] + 1),
            None => default_speaker(),
        })
        .collect()
}

/// Нормировать вектор по длине.
pub(super) fn normalize(vector: &[f32]) -> Vec<f32> {
    let norm: f32 = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm <= f32::EPSILON {
        return vector.to_vec();
    }
    vector.iter().map(|v| v / norm).collect()
}


#[cfg(test)]
mod tests {
    use super::*;




    #[test]
    fn chunk_speaker_is_majority_of_windows() {
        let chunk_of_window = vec![0, 0, 1];
        let labels = vec![Some(0), Some(0), Some(1)];
        let speakers = speakers_by_chunk(2, &chunk_of_window, &labels);
        assert_eq!(speakers, vec!["S1".to_string(), "S2".to_string()]);
    }




    #[test]
    fn dump_writes_windows_and_chunks() {
        let chunks = vec![SpeechChunk {
            start: 16_000,
            samples: vec![0.0; 32_000],
        }];
        let windows = vec![Window {
            chunk: 0,
            offset: 16_000,
            samples: vec![0.0; 16_000],
        }];
        let embeddings = vec![Some(vec![0.1, 0.2, 0.3])];
        let path = std::env::temp_dir().join(format!(
            "asisay-dump-{}-{}.json",
            std::process::id(),
            line!()
        ));
        let params = AsrParams::default();

        dump_embeddings(
            &path,
            &chunks,
            &windows,
            &embeddings,
            &params,
            "3dspeaker",
        )
        .expect("дамп пишется");

        let text = std::fs::read_to_string(&path).expect("дамп читается");
        let dump: serde_json::Value = serde_json::from_str(&text).expect("дамп — валидный JSON");
        // f32 → f64 в JSON даёт погрешность, поэтому сравниваем с допуском.
        let threshold = dump["params"]["threshold"].as_f64().expect("порог");
        assert!((threshold - 0.45).abs() < 1e-6, "порог: {threshold}");
        assert_eq!(dump["chunks"].as_array().expect("куски").len(), 1);
        assert_eq!(dump["windows"].as_array().expect("окна").len(), 1);
        assert_eq!(dump["windows"][0]["chunk"], 0);
        assert_eq!(dump["windows"][0]["t_start"], "00:00:02.000");
        let third = dump["windows"][0]["vec"][2].as_f64().expect("третья компонента");
        assert!((third - 0.3).abs() < 1e-6, "компонента: {third}");

        std::fs::remove_file(&path).ok();
    }
}
