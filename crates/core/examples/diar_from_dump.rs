//! Разбор разделения голосов по дампу эмбеддингов — без прогона ASR.
//!
//! Задача 20261129_653: правку кластеризации надо проверять быстро. Дамп
//! (`asisay-video run --dump-embeddings`) хранит эмбеддинги окон и куски
//! речи; здесь по нему считается то же разделение, что и в пайплайне, — но
//! настоящим кодом ядра, за секунды вместо 20–25 минут прогона.
//!
//! Запуск:
//!   cargo run --release --example diar_from_dump -p asisay-video-core -- <dump.json> [transcript.json]

use std::collections::HashMap;
use std::fs;
use std::time::Instant;

use asisay_video_core::asr::speaker::assign_from_embeddings;
use asisay_video_core::asr::AsrParams;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dump_path) = args.next() else {
        eprintln!("usage: diar_from_dump <dump.json> [transcript.json]");
        std::process::exit(2);
    };
    let transcript_path = args.next();

    let parse_started = Instant::now();
    let raw = fs::read_to_string(&dump_path).expect("дамп читается");
    let dump: serde_json::Value = serde_json::from_str(&raw).expect("дамп — валидный JSON");

    let params_json = &dump["params"];
    let mut params = AsrParams::default();
    if let Some(value) = params_json["threshold"].as_f64() {
        params.speaker_threshold = value as f32;
    }
    if let Some(value) = params_json["window_s"].as_f64() {
        params.speaker_window_s = value as f32;
    }
    if let Some(value) = params_json["hop_s"].as_f64() {
        params.speaker_hop_s = value as f32;
    }
    if let Some(value) = params_json["max_speakers"].as_u64() {
        params.max_speakers = value as usize;
    }

    let chunk_count = dump["chunks"].as_array().map(|c| c.len()).unwrap_or(0);
    let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
    let mut chunk_of_window: Vec<usize> = Vec::new();
    for window in dump["windows"].as_array().into_iter().flatten() {
        let vector = window["vec"].as_array().map(|values| {
            values
                .iter()
                .map(|value| value.as_f64().unwrap_or(0.0) as f32)
                .collect::<Vec<f32>>()
        });
        let chunk = window["chunk"].as_u64().unwrap_or(0) as usize;
        embeddings.push(vector);
        chunk_of_window.push(chunk);
    }

    println!("дамп: {dump_path}");
    println!("окон: {}, кусков: {}", embeddings.len(), chunk_count);
    println!(
        "порог: {}, лимит спикеров: {}",
        params.speaker_threshold, params.max_speakers
    );
    println!("чтение дампа: {:.2} с", parse_started.elapsed().as_secs_f64());

    let started = Instant::now();
    let speakers = assign_from_embeddings(&embeddings, &chunk_of_window, chunk_count, &params);
    println!(
        "разделение голосов: {:.2} с",
        started.elapsed().as_secs_f64()
    );

    let mut counts: HashMap<String, usize> = HashMap::new();
    for speaker in &speakers {
        *counts.entry(speaker.clone()).or_insert(0) += 1;
    }
    let mut ordered: Vec<(&String, &usize)> = counts.iter().collect();
    ordered.sort_by(|left, right| right.1.cmp(left.1));
    println!("спикеров: {}", ordered.len());
    for (speaker, count) in &ordered {
        println!("  {speaker}: {count}");
    }
    if let Some((_, biggest)) = ordered.first() {
        println!("  доля главного: {:.1}%", **biggest as f64 / chunk_count.max(1) as f64 * 100.0);
    }

    if let Some(path) = transcript_path {
        let raw = fs::read_to_string(&path).expect("транскрипт читается");
        let transcript: serde_json::Value =
            serde_json::from_str(&raw).expect("транскрипт — валидный JSON");
        let utterances = transcript["utterances"].as_array().cloned().unwrap_or_default();
        let mut same = 0usize;
        for (utterance, speaker) in utterances.iter().zip(speakers.iter()) {
            if utterance["speaker"].as_str() == Some(speaker.as_str()) {
                same += 1;
            }
        }
        println!(
            "сверка с {path}: совпало {same} из {} реплик",
            utterances.len()
        );
    }
}
