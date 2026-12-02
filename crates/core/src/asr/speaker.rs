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
        // Слияние — только по порогу сходства. Лимит спикеров применяется
        // после кластеризации (`limit_speakers`): пока он участвовал здесь,
        // длинная запись схлопывалась в один голос (задача 20261129_653).
        if score < params.speaker_threshold {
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

    /// Регрессия: кластеризация не сливает кластеры ниже порога
    /// (задача 20261129_653).
    ///
    /// Раньше лимит спикеров участвовал в самом слиянии: пока живых
    /// кластеров было больше лимита, слияние шло независимо от сходства, и
    /// на длинной записи материал стягивался в один голос. Теперь слияние
    /// идёт только по порогу, а лимит применяется после кластеризации.
    ///
    /// Геометрия: 12 групп по 20 окон, внутри группы векторы почти
    /// совпадают, между группами — ортогональны (сходство ниже порога).
    /// Старое поведение стягивало 12 групп в 4 (лимит сработал), новое
    /// сохраняет все 12.
    #[test]
    fn cluster_respects_threshold_over_speaker_limit() {
        use std::collections::HashSet;

        let params = AsrParams {
            speaker_threshold: 0.45,
            max_speakers: 4,
            ..AsrParams::default()
        };
        let groups = 12;
        let per_group = 20;
        // Детерминированный шум (LCG): тест-регрессия не должна зависеть от RNG.
        let mut seed: u32 = 0x1234_5678;
        let mut jitter = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / 16_777_216.0) * 0.1 - 0.05
        };
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        for group in 0..groups {
            let mut base = vec![0.0f32; groups];
            base[group] = 1.0;
            for _ in 0..per_group {
                let vector: Vec<f32> = base.iter().map(|value| value + jitter()).collect();
                embeddings.push(Some(normalize(&vector)));
            }
        }

        let labels = cluster(&embeddings, &params);
        let distinct = labels.iter().flatten().collect::<HashSet<_>>().len();
        assert_eq!(
            distinct, groups,
            "кластеры не должны сливаться ниже порога — лимит спикеров не причина"
        );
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
        let chunk_of_window = vec![0, 0, 1];
        let labels = vec![Some(0), Some(0), Some(1)];
        let speakers = speakers_by_chunk(2, &chunk_of_window, &labels);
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
