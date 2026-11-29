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

use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};

use crate::PipelineError;

use super::models::AsrModels;
use super::vad::SpeechChunk;
use super::AsrParams;

/// Окно аудио, из которого считается эмбеддинг голоса.
struct Window {
    /// Индекс куска, которому принадлежит окно.
    chunk: usize,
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
    let labels = cluster(&embeddings, params);
    let speakers = speakers_by_chunk(chunks.len(), &windows, &labels);

    Ok(speakers)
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

/// Кластеризовать эмбеддинги по сходству голосов.
///
/// Агломеративная кластеризация: сначала каждое окно — отдельный кластер,
/// затем похожие кластеры сливаются, пока сходство выше порога. Так результат
/// не зависит от порядка окон: жадный «первого совпадения» алгоритм
/// закреплял за голосом первое случайное окно и дробил запись на лишние
/// спикеры.
///
/// Кластеры заполняются в порядке появления, поэтому их номера совпадают с
/// порядком первого появления голоса в записи.
fn cluster(embeddings: &[Option<Vec<f32>>], params: &AsrParams) -> Vec<Option<usize>> {
    let mut labels: Vec<Option<usize>> = vec![None; embeddings.len()];

    // Векторы с номерами окон: окна без эмбеддинга в кластеризации не участвуют.
    let mut vectors: Vec<Vec<f32>> = Vec::new();
    let mut owners: Vec<usize> = Vec::new();
    for (index, embedding) in embeddings.iter().enumerate() {
        if let Some(vector) = embedding {
            vectors.push(vector.clone());
            owners.push(index);
        }
    }
    if vectors.is_empty() {
        return labels;
    }

    let count = vectors.len();
    let mut sums: Vec<Vec<f32>> = vectors.clone();
    // Номер окна, на котором кластер появился впервые — по нему нумерируются спикеры.
    let mut first: Vec<usize> = owners.clone();
    // Кластер, в котором сейчас находится каждый вектор.
    let mut owner_cluster: Vec<usize> = (0..count).collect();
    let mut alive: Vec<usize> = (0..count).collect();

    loop {
        if alive.len() <= 1 {
            break;
        }
        // Ищем самую похожую пару кластеров.
        let mut best: Option<(f32, usize, usize)> = None;
        for (position, &left) in alive.iter().enumerate() {
            for &right in alive.iter().skip(position + 1) {
                let score = cosine(&sums[left], &sums[right]);
                if best.map(|(current, _, _)| score > current).unwrap_or(true) {
                    best = Some((score, left, right));
                }
            }
        }
        let Some((score, left, right)) = best else {
            break;
        };
        // Слияние идёт, пока кластеров больше лимита, — иначе голосов
        // окажется больше, чем помещается в запись.
        let over_limit = alive.len() > params.max_speakers.max(1);
        if score < params.speaker_threshold && !over_limit {
            break;
        }

        let merged = std::mem::take(&mut sums[right]);
        for (index, value) in merged.iter().enumerate() {
            sums[left][index] += value;
        }
        first[left] = first[left].min(first[right]);
        for cluster in owner_cluster.iter_mut() {
            if *cluster == right {
                *cluster = left;
            }
        }
        alive.retain(|&cluster| cluster != right);
    }

    // Номера кластеров — по порядку первого появления.
    let mut order = alive.clone();
    order.sort_by_key(|&cluster| first[cluster]);
    let mut number = vec![usize::MAX; count];
    for (index, &cluster) in order.iter().enumerate() {
        number[cluster] = index;
    }
    for (position, &owner) in owners.iter().enumerate() {
        labels[owner] = Some(number[owner_cluster[position]]);
    }

    labels
}

/// Спикер куска — большинство голосов его окон.
///
/// Номера спикеров назначаются по порядку первого появления среди самих
/// реплик: кластер, который не выиграл ни одной реплики, номера не
/// получает — иначе в нумерации были бы пропуски.
fn speakers_by_chunk(
    chunk_count: usize,
    windows: &[Window],
    labels: &[Option<usize>],
) -> Vec<String> {
    let mut votes: Vec<Vec<(usize, usize)>> = vec![Vec::new(); chunk_count];
    for (window, label) in windows.iter().zip(labels.iter()) {
        let Some(cluster) = label else { continue };
        let counts = &mut votes[window.chunk];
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
fn normalize(vector: &[f32]) -> Vec<f32> {
    let norm: f32 = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm <= f32::EPSILON {
        return vector.to_vec();
    }
    vector.iter().map(|v| v / norm).collect()
}

/// Косинусное сходство векторов.
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= f32::EPSILON || nb <= f32::EPSILON {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(chunk: usize) -> Window {
        Window {
            chunk,
            samples: vec![0.0; 16000],
        }
    }

    #[test]
    fn similar_vectors_share_cluster() {
        let a = normalize(&[1.0, 0.0, 0.0]);
        let b = normalize(&[0.99, 0.1, 0.0]);
        let c = normalize(&[0.0, 1.0, 0.0]);
        let params = AsrParams {
            speaker_threshold: 0.9,
            ..AsrParams::default()
        };
        let labels = cluster(&[Some(a), Some(b), Some(c)], &params);
        assert_eq!(labels[0], Some(0));
        assert_eq!(labels[1], Some(0), "похожий голос — тот же кластер");
        assert_eq!(labels[2], Some(1), "другой голос — новый кластер");
    }

    #[test]
    fn missing_embedding_leaves_label_empty() {
        let params = AsrParams::default();
        let labels = cluster(&[None, Some(vec![1.0, 0.0])], &params);
        assert_eq!(labels[0], None);
        assert_eq!(labels[1], Some(0));
    }

    #[test]
    fn chunk_speaker_is_majority_of_windows() {
        let windows = vec![window(0), window(0), window(1)];
        let labels = vec![Some(0), Some(0), Some(1)];
        let speakers = speakers_by_chunk(2, &windows, &labels);
        assert_eq!(speakers, vec!["S1".to_string(), "S2".to_string()]);
    }

    #[test]
    fn cosine_of_orthogonal_vectors_is_zero() {
        let a = [1.0, 0.0];
        let b = [0.0, 1.0];
        assert!(cosine(&a, &b).abs() < 1e-6);
        assert!((cosine(&a, &a) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn partition_does_not_depend_on_window_order() {
        let params = AsrParams {
            speaker_threshold: 0.9,
            ..AsrParams::default()
        };
        let a = normalize(&[1.0, 0.0, 0.0]);
        let b = normalize(&[0.99, 0.1, 0.0]);
        let c = normalize(&[0.0, 1.0, 0.0]);
        let forward = cluster(
            &[Some(a.clone()), Some(b.clone()), Some(c.clone())],
            &params,
        );
        let backward = cluster(&[Some(c), Some(b), Some(a)], &params);

        assert_eq!(forward[0], forward[1], "похожие голоса — один кластер");
        assert_ne!(forward[0], forward[2], "другой голос — отдельный кластер");
        assert_eq!(backward[1], backward[2], "порядок окон не меняет разбиение");
        assert_ne!(backward[0], backward[1]);
    }

    #[test]
    fn speaker_numbers_follow_first_appearance() {
        let params = AsrParams {
            speaker_threshold: 0.9,
            ..AsrParams::default()
        };
        let a = normalize(&[1.0, 0.0, 0.0]);
        let c = normalize(&[0.0, 1.0, 0.0]);
        let labels = cluster(&[Some(a.clone()), Some(c.clone()), Some(a)], &params);
        assert_eq!(
            labels,
            vec![Some(0), Some(1), Some(0)],
            "номера — по порядку первого появления"
        );
    }
}
