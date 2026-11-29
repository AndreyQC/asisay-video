//! Оркестрация слоёв пайплайна и запись артефактов.
//!
//! Артефакты представления (архитектура §2):
//!
//! ```text
//! video.mp4
//! ├── scenes.jsonl      # сцены: границы, кадр, OCR, описание
//! ├── transcript.json   # реплики: время, спикер, текст
//! ├── frames/*.png      # кадры-скриншоты
//! └── index.db          # SQLite FTS5
//! ```
//!
//! Каждый слой производный и пересобираемый отдельно; версия пайплайна и
//! параметры моделей хранятся в метаданных (REQ-00009).

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use asisay_video_format::{PipelineMeta, Scene, Transcript};

use crate::asr::AsrParams;
use crate::frame::FrameParams;
use crate::scene::{DetectParams, FfmpegTools};
use crate::{PipelineError, PipelineSummary, Stage};

/// Параметры прогона пайплайна.
#[derive(Debug, Clone, PartialEq)]
pub struct RunParams {
    /// Параметры детекта сцен.
    pub detect: DetectParams,
    /// Параметры извлечения кадров и OCR.
    pub frame: FrameParams,
    /// Параметры распознавания речи и диаризации.
    pub asr: AsrParams,
}

impl Default for RunParams {
    fn default() -> Self {
        Self {
            detect: DetectParams::default(),
            frame: FrameParams::default(),
            asr: AsrParams::default(),
        }
    }
}

/// Выполнить слои `stages` для видеозаписи и записать артефакты в `out`.
///
/// Незавершённые слои дают ошибку `NotImplemented` с указанием
/// требования — по конвенции §8 код пишется только по утверждённым
/// требованиям.
pub fn run(
    video: &Path,
    out: &Path,
    stages: &[Stage],
    params: &RunParams,
    tools: &FfmpegTools,
) -> Result<PipelineSummary, PipelineError> {
    fs::create_dir_all(out)?;
    fs::create_dir_all(out.join("frames"))?;

    let mut scenes: Vec<Scene> = Vec::new();
    let mut transcript = Transcript::default();
    let mut detect_stats: Option<(u64, u64, u64)> = None;
    // Номера опорных кадров: из слоя детекта или из метаданных прошлого
    // прогона — слой кадров должен пересобираться отдельно (REQ-00009).
    let mut reference_indices: Vec<u64> = Vec::new();

    for stage in stages {
        match stage {
            Stage::SceneDetect => {
                let result = crate::scene::detect_with_tools(video, &params.detect, tools)?;
                detect_stats = Some((
                    result.frames_total,
                    result.frames_above_threshold,
                    result.scroll_candidates,
                ));
                reference_indices = result.reference_indices.clone();
                scenes = result.scenes;
                write_scenes(out, &scenes)?;
            }
            Stage::FramesAndOcr => {
                if reference_indices.is_empty() {
                    reference_indices = read_reference_indices(out)?;
                }
                if reference_indices.is_empty() {
                    return Err(PipelineError::Invalid(
                        "неизвестны опорные кадры сцен: сначала выполни слой детекта \
                         (--stages scene)"
                            .into(),
                    ));
                }
                // Сцены берутся из файла: слой кадров пересобирается отдельно
                // от детекта (REQ-00009).
                if scenes.is_empty() {
                    scenes = read_scenes(out)?;
                }
                let meta = tools.probe(video)?;
                crate::frame::extract::extract_scene_frames(
                    video,
                    &reference_indices,
                    meta.fps,
                    meta.width,
                    meta.height,
                    &out.join("frames"),
                    tools,
                    &params.frame,
                )?;

                // OCR — локально, на моделях из конфигурации.
                let models = crate::frame::ocr::ensure_models(&crate::frame::ocr::models_dir())?;
                let engine = models.engine()?;
                let mut texts = recognize_all(
                    &engine,
                    &out.join("frames"),
                    scenes.len(),
                )?;
                for (scene, text) in scenes.iter_mut().zip(texts.drain(..)) {
                    scene.ocr_text = text;
                }
                write_scenes(out, &scenes)?;
            }
            Stage::Asr => {
                // Транскрипт генерируется пайплайном: декод аудио, VAD,
                // распознавание и диаризация — один прогон (REQ-00006,
                // REQ-00010).
                transcript = crate::asr::transcribe(video, &params.asr, tools)?;
                write_transcript(out, &transcript)?;
            }
            Stage::Join => {
                return Err(PipelineError::NotImplemented("join (REQ-00007)"));
            }
            Stage::Index => {
                return Err(PipelineError::NotImplemented("индекс (REQ-00008)"));
            }
        }

        // Метаданные пишутся после каждого слоя: если следующий слой
        // упадёт, состояние уже сохранено и слой можно пересобрать отдельно
        // (REQ-00009).
        write_state(
            out,
            params,
            detect_stats,
            &reference_indices,
        )?;
    }

    let meta = read_meta(out);
    write_transcript(out, &transcript)?;

    Ok(PipelineSummary {
        scenes: scenes.len(),
        utterances: transcript.utterances.len(),
        pipeline_version: meta.pipeline_version,
    })
}

/// Распознать текст на всех кадрах сцен — параллельно по кадрам.
///
/// Кадры независимы, а движок внутри распознаёт блоки сам (пул сессий
/// ONNX Runtime), поэтому параллелизм по кадрам и по блокам не смешивается:
/// каждый кадр обрабатывается целиком в своём потоке.
fn recognize_all(
    engine: &paddleocr_rs_onnx::OcrEngine,
    frames_dir: &Path,
    count: usize,
) -> Result<Vec<String>, PipelineError> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    let results: Mutex<Vec<Option<String>>> = Mutex::new((0..count).map(|_| None).collect());
    let errors: Mutex<Vec<PipelineError>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    let threads = crate::frame::extract::thread_count(count);

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let position = next.fetch_add(1, Ordering::Relaxed);
                    if position >= count {
                        break;
                    }
                    let path = frames_dir.join(format!("s{:03}.png", position + 1));
                    match crate::frame::ocr::recognize(engine, &path) {
                        Ok(blocks) => {
                            let text = crate::frame::ocr::blocks_to_text(&blocks);
                            results.lock().expect("счётчик результатов")[position] = Some(text);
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

/// Записать состояние прогона в `meta.json`.
///
/// Пишется после каждого слоя: если следующий слой упадёт, состояние уже
/// сохранено и слой можно пересобрать отдельно (REQ-00009).
fn write_state(
    out: &Path,
    params: &RunParams,
    detect_stats: Option<(u64, u64, u64)>,
    reference_indices: &[u64],
) -> Result<(), PipelineError> {
    let mut meta = build_meta(&params.detect);
    if let Some((total, above, scroll)) = detect_stats {
        meta.params.insert("detect.frames_total".into(), total.to_string());
        meta.params
            .insert("detect.frames_above_threshold".into(), above.to_string());
        meta.params
            .insert("detect.scroll_candidates".into(), scroll.to_string());
    }
    if !reference_indices.is_empty() {
        // Номера опорных кадров — по ним слой кадров пересобирается отдельно
        // (REQ-00009).
        if let Ok(json) = serde_json::to_string(reference_indices) {
            meta.params
                .insert("detect.reference_indices".into(), json);
        }
    }
    meta.params
        .insert("frame.upscale".into(), params.frame.upscale.to_string());
    meta.params
        .insert("frame.binarize".into(), params.frame.binarize.to_string());
    meta.params.insert(
        "frame.ocr_engine".into(),
        params.frame.ocr_engine.to_string(),
    );
    meta.params.insert(
        "frame.binarize_radius".into(),
        params.frame.binarize_radius.to_string(),
    );
    meta.params
        .insert("frame.binarize_k".into(), params.frame.binarize_k.to_string());

    // ASR: модель и параметры — по ним результат воспроизводим (REQ-00009).
    meta.models.insert("asr".into(), params.asr.model.clone());
    meta.models.insert("vad".into(), "silero_vad".into());
    meta.models.insert("speaker".into(), "3dspeaker".into());
    meta.params
        .insert("asr.language".into(), params.asr.language.clone());
    meta.params.insert("asr.task".into(), params.asr.task.clone());
    meta.params
        .insert("asr.num_threads".into(), params.asr.num_threads.to_string());
    meta.params
        .insert("asr.diarize".into(), params.asr.diarize.to_string());
    meta.params
        .insert("asr.prompt".into(), params.asr.initial_prompt.clone());
    meta.params.insert(
        "asr.vad_threshold".into(),
        params.asr.vad_threshold.to_string(),
    );
    meta.params.insert(
        "asr.vad_min_silence_ms".into(),
        params.asr.vad_min_silence_ms.to_string(),
    );
    meta.params.insert(
        "asr.speaker_threshold".into(),
        params.asr.speaker_threshold.to_string(),
    );
    meta.params.insert(
        "asr.speaker_window_s".into(),
        params.asr.speaker_window_s.to_string(),
    );
    meta.params.insert(
        "asr.vad_min_speech_ms".into(),
        params.asr.vad_min_speech_ms.to_string(),
    );
    meta.params.insert(
        "asr.vad_max_speech_s".into(),
        params.asr.vad_max_speech_s.to_string(),
    );
    write_meta(out, &meta)
}

/// Метаданные представления: версия пайплайна и параметры слоёв.
pub fn build_meta(detect: &DetectParams) -> PipelineMeta {
    let mut meta = PipelineMeta {
        pipeline_version: crate::PIPELINE_VERSION.to_string(),
        created_at: String::new(),
        ..Default::default()
    };
    meta.params.insert(
        "detect.frame".into(),
        format!("{}x{}", detect.frame_width, detect.frame_height),
    );
    meta.params.insert(
        "detect.scene_threshold".into(),
        detect.scene_threshold.to_string(),
    );
    meta.params.insert(
        "detect.confirm_seconds".into(),
        detect.confirm_seconds.to_string(),
    );
    meta.params.insert(
        "detect.min_component_px".into(),
        detect.min_component_px.to_string(),
    );
    meta.params.insert(
        "detect.brightness_threshold".into(),
        detect.brightness_threshold.to_string(),
    );
    meta.params.insert(
        "detect.camera_roi".into(),
        match detect.camera_roi_pixels(detect.frame_width as usize, detect.frame_height as usize) {
            Some((x0, y0, x1, y1)) => format!("{x0},{y0},{x1},{y1}"),
            None => "none".to_string(),
        },
    );
    meta.params.insert(
        "detect.scroll".into(),
        format!(
            "shift_y<={},shift_x<={},match<={},drop>={},coverage>={}",
            detect.scroll.max_shift_y,
            detect.scroll.max_shift_x,
            detect.scroll.match_ratio,
            detect.scroll.drop_ratio,
            detect.scroll.coverage
        ),
    );
    meta
}

/// Записать сцены в `scenes.jsonl` — по одной записи на строку.
pub fn write_scenes(out: &Path, scenes: &[Scene]) -> Result<(), PipelineError> {
    let path = out.join("scenes.jsonl");
    let file = File::create(&path)?;
    let mut writer = BufWriter::new(file);
    for scene in scenes {
        let line = serde_json::to_string(scene)
            .map_err(|e| PipelineError::Io(format!("сериализация сцены: {e}")))?;
        writeln!(writer, "{line}")?;
    }
    writer.flush()?;
    Ok(())
}

/// Прочитать сцены из `scenes.jsonl`.
pub fn read_scenes(out: &Path) -> Result<Vec<Scene>, PipelineError> {
    let path = out.join("scenes.jsonl");
    let content = fs::read_to_string(&path)?;
    let mut scenes = Vec::new();
    for (n, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let scene = serde_json::from_str(line)
            .map_err(|e| PipelineError::Io(format!("сцена в строке {}: {e}", n + 1)))?;
        scenes.push(scene);
    }
    Ok(scenes)
}

/// Записать транскрипт в `transcript.json`.
pub fn write_transcript(out: &Path, transcript: &Transcript) -> Result<(), PipelineError> {
    let path = out.join("transcript.json");
    let json = serde_json::to_string_pretty(transcript)
        .map_err(|e| PipelineError::Io(format!("сериализация транскрипта: {e}")))?;
    fs::write(path, json)?;
    Ok(())
}

/// Прочитать метаданные из `meta.json` (пустые, если файла нет).
pub fn read_meta(out: &Path) -> PipelineMeta {
    let path = out.join("meta.json");
    let Ok(content) = fs::read_to_string(path) else {
        return PipelineMeta::default();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

/// Прочитать номера опорных кадров сцен из метаданных.
///
/// Нужно для пересборки слоя кадров отдельно от детекта (REQ-00009).
pub fn read_reference_indices(out: &Path) -> Result<Vec<u64>, PipelineError> {
    let meta = read_meta(out);
    let Some(raw) = meta.params.get("detect.reference_indices") else {
        return Ok(Vec::new());
    };
    serde_json::from_str(raw).map_err(|e| {
        PipelineError::Invalid(format!("не разобран список опорных кадров: {e}"))
    })
}

/// Записать метаданные в `meta.json`.
pub fn write_meta(out: &Path, meta: &PipelineMeta) -> Result<(), PipelineError> {
    let path = out.join("meta.json");
    let json = serde_json::to_string_pretty(meta)
        .map_err(|e| PipelineError::Io(format!("сериализация метаданных: {e}")))?;
    fs::write(path, json)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Roi;

    #[test]
    fn meta_carries_pipeline_version_and_params() {
        let detect = DetectParams {
            camera_roi: Some(Roi {
                x0: 0.5,
                y0: 0.0,
                x1: 1.0,
                y1: 0.5,
            }),
            ..DetectParams::default()
        };
        let meta = build_meta(&detect);
        assert_eq!(meta.pipeline_version, crate::PIPELINE_VERSION);
        assert_eq!(meta.params.get("detect.frame").unwrap(), "480x270");
        assert_eq!(meta.params.get("detect.camera_roi").unwrap(), "240,0,480,135");
    }

    #[test]
    fn scenes_roundtrip_through_jsonl() {
        let dir = std::env::temp_dir().join(format!(
            "asisay-scene-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let scenes = vec![Scene {
            scene_id: 1,
            t_start: "00:00:00.000".into(),
            t_end: "00:00:10.000".into(),
            frame: "frames/s001.png".into(),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "abc".into(),
        }];
        write_scenes(&dir, &scenes).expect("сцены записаны");
        let back = read_scenes(&dir).expect("сцены прочитаны");
        assert_eq!(back, scenes);
        let _ = fs::remove_dir_all(&dir);
    }
}
