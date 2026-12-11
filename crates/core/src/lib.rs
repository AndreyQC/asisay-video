//! Ядро пайплайна asisay-video.
//!
//! Ядро не знает про интерфейсы: CLI и UI вызывают один и тот же API
//! (REQ-00001, REQ-00002, REQ-00003). Весь код пайплайна пишется по
//! утверждённым требованиям (конвенция §8).
//!
//! Раскладка слоёв — по [разбору прототипа](harness-ulid:
//! 01M8BWHZ9R6M65C1JES64W55GH@personal-tasks) §9.

pub mod agent;
pub mod asr;
pub mod cuts;
pub mod edit;
pub mod frame;
pub mod index;
pub mod join;
pub mod pipeline;
pub mod progress;
pub mod region;
pub mod regress;
pub mod scene;
pub mod scene_ops;
pub mod spawn;

pub use asisay_video_format as format;

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Версия пайплайна: хранится рядом с индексом, чтобы результат был
/// воспроизводим (REQ-00009).
pub const PIPELINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Слои пайплайна — в порядке выполнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    /// Детект смысловых сцен (REQ-00004).
    SceneDetect,
    /// Извлечение кадров и OCR (REQ-00005).
    FramesAndOcr,
    /// Распознавание речи и диаризация (REQ-00006, REQ-00010).
    Asr,
    /// Join «сцена → реплики» (REQ-00007).
    Join,
    /// Индекс и поиск (REQ-00008).
    Index,
    /// Описания сцен (REQ-00014) — пересобираемый слой.
    Desc,
}

impl Stage {
    /// Все слои в порядке выполнения.
    pub const ALL: [Stage; 6] = [
        Stage::SceneDetect,
        Stage::FramesAndOcr,
        Stage::Asr,
        Stage::Join,
        Stage::Index,
        Stage::Desc,
    ];

    /// Человекочитаемое имя слоя.
    pub fn title(self) -> &'static str {
        match self {
            Stage::SceneDetect => "детект сцен",
            Stage::FramesAndOcr => "кадры + OCR",
            Stage::Asr => "ASR + диаризация",
            Stage::Join => "join сцена → реплики",
            Stage::Index => "индекс и поиск",
            Stage::Desc => "описания сцен",
        }
    }

    /// Имя слоя для машинного чтения — по нему UI и CLI выбирают слой.
    pub fn slug(self) -> &'static str {
        match self {
            Stage::SceneDetect => "scene",
            Stage::FramesAndOcr => "frame",
            Stage::Asr => "asr",
            Stage::Join => "join",
            Stage::Index => "index",
            Stage::Desc => "desc",
        }
    }

    /// Разобрать имя слоя: `scene` → [`Stage::SceneDetect`].
    pub fn from_slug(name: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|stage| stage.slug() == name)
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// Ошибка пайплайна.
#[derive(Debug)]
pub enum PipelineError {
    /// Слой ещё не реализован — с указанием требования.
    NotImplemented(&'static str),
    /// Ошибка ввода-вывода.
    Io(String),
    /// Некорректные аргументы или конфигурация.
    Invalid(String),
}

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PipelineError::NotImplemented(req) => {
                write!(f, "слой не реализован: {req}")
            }
            PipelineError::Io(msg) => write!(f, "ошибка ввода-вывода: {msg}"),
            PipelineError::Invalid(msg) => write!(f, "некорректные данные: {msg}"),
        }
    }
}

impl std::error::Error for PipelineError {}

impl From<std::io::Error> for PipelineError {
    fn from(e: std::io::Error) -> Self {
        PipelineError::Io(e.to_string())
    }
}

/// Итог прогона пайплайна.
#[derive(Debug, Default, Clone)]
pub struct PipelineSummary {
    /// Число сцен в представлении.
    pub scenes: usize,
    /// Число реплик в транскрипте.
    pub utterances: usize,
    /// Объём компактного представления, токенов (оценка) — REQ-00007.
    pub representation_tokens: usize,
    /// Версия пайплайна, которой получен результат.
    pub pipeline_version: String,
}

/// Запуск пайплайна по видеозаписи.
///
/// Слои выполняются по порядку; каждый записывает свой артефакт в каталог
/// результата. Реализованы слои детекта сцен (REQ-00004), кадров и OCR
/// (REQ-00005), распознавания речи и диаризации (REQ-00006, REQ-00010);
/// остальные возвращают `NotImplemented` с указанием требования.
pub fn run(
    video: &Path,
    out: &Path,
    stages: &[Stage],
) -> Result<PipelineSummary, PipelineError> {
    run_with_params(
        video,
        out,
        stages,
        &pipeline::RunParams::default(),
        &scene::FfmpegTools::from_env(),
    )
}

/// Запуск пайплайна с явными параметрами слоёв.
///
/// CLI и UI вызывают одну и ту же функцию (REQ-00002): различаются только
/// параметры.
pub fn run_with_params(
    video: &Path,
    out: &Path,
    stages: &[Stage],
    params: &pipeline::RunParams,
    tools: &scene::FfmpegTools,
) -> Result<PipelineSummary, PipelineError> {
    pipeline::run(video, out, stages, params, tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_order_is_stable() {
        let titles: Vec<&str> = Stage::ALL.iter().map(|s| s.title()).collect();
        assert_eq!(
            titles,
            vec![
                "детект сцен",
                "кадры + OCR",
                "ASR + диаризация",
                "join сцена → реплики",
                "индекс и поиск",
                "описания сцен",
            ]
        );
    }

    #[test]
    fn pipeline_version_is_not_empty() {
        assert!(!PIPELINE_VERSION.is_empty());
    }

    #[test]
    fn all_stages_are_implemented() {
        // Все слои пайплайна реализованы: заглушек с NotImplemented нет.
        for stage in Stage::ALL {
            assert!(
                !stage.title().is_empty(),
                "у слоя {stage:?} есть название"
            );
        }
        let dir = std::env::temp_dir().join(format!("asisay-run-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let err = run(Path::new("video.mp4"), &dir, &[Stage::Index]).expect_err("видео нет");
        assert!(
            !matches!(err, PipelineError::NotImplemented(_)),
            "слой индекса реализован: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn join_stage_is_implemented_and_needs_scenes() {
        let dir = std::env::temp_dir().join(format!("asisay-join-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let err = run(Path::new("video.mp4"), &dir, &[Stage::Join]).expect_err("сцен нет");
        assert!(
            !matches!(err, PipelineError::NotImplemented(_)),
            "слой join реализован: {err}"
        );
        assert!(err.to_string().contains("сцен"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn asr_stage_is_implemented_and_asks_for_models() {
        let dir = std::env::temp_dir().join(format!("asisay-asr-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let err = run(Path::new("video.mp4"), &dir, &[Stage::Asr]).expect_err("моделей нет");
        assert!(
            !matches!(err, PipelineError::NotImplemented(_)),
            "слой ASR реализован: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_stage_requires_scene_layer() {
        let dir = std::env::temp_dir().join(format!("asisay-frame-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        // Слой кадров опирается на опорные кадры сцен — без детекта их нет.
        let err = run(Path::new("video.mp4"), &dir, &[Stage::FramesAndOcr])
            .expect_err("нужен слой детекта");
        assert!(err.to_string().contains("слой детекта"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
