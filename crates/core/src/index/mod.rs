//! Индекс и поиск по представлению (REQ-00008), версионирование (REQ-00009).
//!
//! Базовый поиск — полнотекстовый (SQLite FTS5) по `ocr_text` и
//! транскрипту: быстро, офлайн, без эмбеддингов. Фильтр по спикеру
//! работает, потому что диаризация обязательна (REQ-00010). Эмбеддинги
//! для смысловых запросов — вне MVP.

use std::path::Path;

use asisay_video_format::{PipelineMeta, Scene, Transcript};

use crate::PipelineError;

/// Построение индекса представления.
pub fn build_index(
    _scenes: &[Scene],
    _transcript: &Transcript,
    _meta: &PipelineMeta,
    _path: &Path,
) -> Result<(), PipelineError> {
    Err(PipelineError::NotImplemented("индекс и поиск (REQ-00008)"))
}

/// Поисковая выдача: сцена, таймкод, кадр и совпавший текст.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub scene_id: u32,
    pub t_start: String,
    pub frame: String,
    pub snippet: String,
}

/// Полнотекстовый поиск по индексу.
pub fn search(_query: &str, _path: &Path) -> Result<Vec<Hit>, PipelineError> {
    Err(PipelineError::NotImplemented("поиск (REQ-00008)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_carries_timecode_and_frame() {
        let hit = Hit {
            scene_id: 42,
            t_start: "00:23:14.200".into(),
            frame: "frames/s042.png".into(),
            snippet: "XLSX → CSV".into(),
        };
        assert_eq!(hit.scene_id, 42);
        assert!(hit.t_start.contains(':'));
        assert!(hit.frame.ends_with(".png"));
    }
}
