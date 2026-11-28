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

use crate::scene::{DetectParams, FfmpegTools};
use crate::{PipelineError, PipelineSummary, Stage};

/// Параметры прогона пайплайна.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunParams {
    /// Параметры детекта сцен.
    pub detect: DetectParams,
}

impl Default for RunParams {
    fn default() -> Self {
        Self {
            detect: DetectParams::default(),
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
    let transcript = Transcript::default();
    let mut detect_stats: Option<(u64, u64, u64)> = None;

    for stage in stages {
        match stage {
            Stage::SceneDetect => {
                let result = crate::scene::detect_with_tools(video, &params.detect, tools)?;
                detect_stats = Some((
                    result.frames_total,
                    result.frames_above_threshold,
                    result.scroll_candidates,
                ));
                scenes = result.scenes;
                write_scenes(out, &scenes)?;
            }
            Stage::FramesAndOcr => {
                return Err(PipelineError::NotImplemented(
                    "кадры + OCR (REQ-00005)",
                ));
            }
            Stage::Asr => {
                return Err(PipelineError::NotImplemented(
                    "ASR + диаризация (REQ-00006, REQ-00010)",
                ));
            }
            Stage::Join => {
                return Err(PipelineError::NotImplemented("join (REQ-00007)"));
            }
            Stage::Index => {
                return Err(PipelineError::NotImplemented("индекс (REQ-00008)"));
            }
        }
    }

    let mut meta = build_meta(&params.detect);
    if let Some((total, above, scroll)) = detect_stats {
        meta.params.insert("detect.frames_total".into(), total.to_string());
        meta.params.insert("detect.frames_above_threshold".into(), above.to_string());
        meta.params.insert("detect.scroll_candidates".into(), scroll.to_string());
    }
    write_meta(out, &meta)?;
    write_transcript(out, &transcript)?;

    Ok(PipelineSummary {
        scenes: scenes.len(),
        utterances: transcript.utterances.len(),
        pipeline_version: meta.pipeline_version,
    })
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
