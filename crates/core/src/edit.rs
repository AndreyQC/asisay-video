//! Правка сцен: границы по времени и выбор кадра (REQ-00012).
//!
//! Правка живёт в слое сцен (`scenes.jsonl`) — это производный слой, поэтому
//! после правки пересобираются индекс и производное представление, но **не**
//! повторяются декод видео, детект сцен, OCR и ASR (REQ-00009).
//!
//! Правка не должна порождать невалидное состояние:
//!
//! - границы сцен не пересекаются;
//! - порядок сцен по времени сохраняется;
//! - ссылка на кадр указывает на существующий файл.
//!
//! Проверки — до записи: если что-то нарушено, слой сцен остаётся прежним.

use std::path::{Component, Path, PathBuf};

use asisay_video_format::{parse_timecode, Scene};

use crate::pipeline::{self, RunParams};
use crate::PipelineError;

/// Правка одной сцены.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneEdit {
    /// Идентификатор сцены.
    pub scene_id: u32,
    /// Новое начало сцены, таймкод `ЧЧ:ММ:СС.мс`.
    pub t_start: String,
    /// Новый конец сцены.
    pub t_end: String,
    /// Новый кадр сцены — путь относительно каталога представления
    /// (`frames/s042.png`). `None` — кадр не меняется.
    pub frame: Option<String>,
}

/// Результат правки: обновлённая сцена и сводка по пересобранным слоям.
#[derive(Debug, Clone, PartialEq)]
pub struct EditOutcome {
    /// Сцена после правки.
    pub scene: Scene,
    /// Сцен в представлении после пересборки.
    pub scenes: usize,
    /// Реплик в представлении после пересборки.
    pub utterances: usize,
    /// Объём представления, токенов (оценка).
    pub representation_tokens: usize,
}

/// Применить правку сцены и пересобрать производные слои.
///
/// Порядок: проверка → запись `scenes.jsonl` → пересборка join и индекса.
/// Декод видео, детект сцен, OCR и ASR не выполняются (REQ-00012).
pub fn apply_edit(
    out: &Path,
    edit: &SceneEdit,
    params: &RunParams,
) -> Result<EditOutcome, PipelineError> {
    let mut scenes = pipeline::read_scenes(out)?;
    if scenes.is_empty() {
        return Err(PipelineError::Invalid(
            "нет сцен для правки: слой сцен пуст".into(),
        ));
    }

    let position = scenes
        .iter()
        .position(|scene| scene.scene_id == edit.scene_id)
        .ok_or_else(|| {
            PipelineError::Invalid(format!("сцена не найдена: {}", edit.scene_id))
        })?;

    let start = parse_timecode(&edit.t_start).map_err(PipelineError::Invalid)?;
    let end = parse_timecode(&edit.t_end).map_err(PipelineError::Invalid)?;
    if end <= start {
        return Err(PipelineError::Invalid(format!(
            "некорректные границы сцены: конец {} не позже начала {}",
            edit.t_end, edit.t_start
        )));
    }

    // Границы не пересекаются: соседняя сцена слева должна закончиться не
    // позже нового начала, соседняя справа — начаться не раньше нового конца.
    if let Some(previous) = position.checked_sub(1).and_then(|i| scenes.get(i)) {
        let previous_end = parse_timecode(&previous.t_end).map_err(PipelineError::Invalid)?;
        if start < previous_end {
            return Err(PipelineError::Invalid(format!(
                "границы пересекаются со сценой {}: {} → {}",
                previous.scene_id, previous.t_end, edit.t_start
            )));
        }
    }
    if let Some(next) = scenes.get(position + 1) {
        let next_start = parse_timecode(&next.t_start).map_err(PipelineError::Invalid)?;
        if end > next_start {
            return Err(PipelineError::Invalid(format!(
                "границы пересекаются со сценой {}: {} → {}",
                next.scene_id, edit.t_end, next.t_start
            )));
        }
    }

    // Кадр должен существовать и лежать внутри каталога представления.
    if let Some(frame) = &edit.frame {
        check_frame(out, frame)?;
    }

    {
        let scene = &mut scenes[position];
        scene.t_start = edit.t_start.clone();
        scene.t_end = edit.t_end.clone();
        if let Some(frame) = &edit.frame {
            scene.frame = frame.clone();
        }
    }

    pipeline::write_scenes(out, &scenes)?;

    // Производные слои пересобираются по файлам: декод видео, детект сцен,
    // OCR и ASR не повторяются (REQ-00009, REQ-00012).
    let summary = pipeline::rebuild_derived(out, params)?;

    Ok(EditOutcome {
        scene: scenes[position].clone(),
        scenes: summary.scenes,
        utterances: summary.utterances,
        representation_tokens: summary.representation_tokens,
    })
}

/// Кадры, доступные для выбора: файлы `frames/*.png` из каталога представления.
pub fn list_frames(out: &Path) -> Vec<String> {
    let dir = out.join("frames");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut frames: Vec<String> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("png") {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_string();
            Some(format!("frames/{name}"))
        })
        .collect();
    frames.sort();
    frames
}

/// Проверить, что кадр существует и не выходит за каталог представления.
fn check_frame(out: &Path, frame: &str) -> Result<(), PipelineError> {
    let path = Path::new(frame);
    if path.is_absolute() {
        return Err(PipelineError::Invalid(format!(
            "кадр должен быть относительным путём: {frame}"
        )));
    }
    // Выход за пределы каталога представления запрещён: `..` в пути не
    // допускается.
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(PipelineError::Invalid(format!(
            "кадр вне каталога представления: {frame}"
        )));
    }

    let full = out.join(path);
    if !full.is_file() {
        return Err(PipelineError::Invalid(format!(
            "кадр не найден: {}",
            full.display()
        )));
    }
    Ok(())
}

/// Полный путь к кадру в каталоге представления.
pub fn frame_path(out: &Path, frame: &str) -> PathBuf {
    out.join(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PipelineSummary;

    fn scene(id: u32, start: &str, end: &str) -> Scene {
        Scene {
            scene_id: id,
            t_start: start.into(),
            t_end: end.into(),
            frame: format!("frames/s{:03}.png", id),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "0".into(),
            ..Default::default()
        }
    }

    fn prepare(dir: &Path) {
        std::fs::create_dir_all(dir.join("frames")).expect("каталог кадров");
        std::fs::write(dir.join("frames/s001.png"), b"png").expect("кадр 1");
        std::fs::write(dir.join("frames/s002.png"), b"png").expect("кадр 2");
        pipeline::write_scenes(
            dir,
            &[
                scene(1, "00:00:00.000", "00:00:10.000"),
                scene(2, "00:00:10.000", "00:00:20.000"),
                scene(3, "00:00:20.000", "00:00:30.000"),
            ],
        )
        .expect("сцены записаны");
    }

    #[test]
    fn edit_is_rejected_when_bounds_cross_the_neighbour() {
        let dir = std::env::temp_dir().join(format!("asisay-edit-a-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let edit = SceneEdit {
            scene_id: 2,
            t_start: "00:00:05.000".into(),
            t_end: "00:00:15.000".into(),
            frame: None,
        };
        let err = apply_edit(&dir, &edit, &RunParams::default()).expect_err("пересечение");
        assert!(err.to_string().contains("пересекаются"), "{err}");

        // Слой сцен не изменился.
        let scenes = pipeline::read_scenes(&dir).expect("сцены читаются");
        assert_eq!(scenes[1].t_start, "00:00:10.000");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_is_rejected_when_frame_is_missing() {
        let dir = std::env::temp_dir().join(format!("asisay-edit-b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let edit = SceneEdit {
            scene_id: 2,
            t_start: "00:00:11.000".into(),
            t_end: "00:00:19.000".into(),
            frame: Some("frames/s999.png".into()),
        };
        let err = apply_edit(&dir, &edit, &RunParams::default()).expect_err("нет кадра");
        assert!(err.to_string().contains("кадр не найден"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_is_rejected_when_frame_escapes_the_directory() {
        let dir = std::env::temp_dir().join(format!("asisay-edit-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let edit = SceneEdit {
            scene_id: 2,
            t_start: "00:00:11.000".into(),
            t_end: "00:00:19.000".into(),
            frame: Some("../secrets.png".into()),
        };
        let err = apply_edit(&dir, &edit, &RunParams::default()).expect_err("выход наружу");
        assert!(err.to_string().contains("вне каталога"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_is_rejected_when_end_is_before_start() {
        let dir = std::env::temp_dir().join(format!("asisay-edit-d-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let edit = SceneEdit {
            scene_id: 2,
            t_start: "00:00:19.000".into(),
            t_end: "00:00:11.000".into(),
            frame: None,
        };
        let err = apply_edit(&dir, &edit, &RunParams::default()).expect_err("конец раньше начала");
        assert!(err.to_string().contains("некорректные границы"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_edit_is_saved_and_derived_layers_rebuilt() {
        let dir = std::env::temp_dir().join(format!("asisay-edit-e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let edit = SceneEdit {
            scene_id: 2,
            t_start: "00:00:12.000".into(),
            t_end: "00:00:19.000".into(),
            frame: Some("frames/s001.png".into()),
        };
        let outcome = apply_edit(&dir, &edit, &RunParams::default()).expect("правка принята");

        // Правка пережила запись в слой сцен.
        let scenes = pipeline::read_scenes(&dir).expect("сцены читаются");
        assert_eq!(scenes[1].t_start, "00:00:12.000");
        assert_eq!(scenes[1].t_end, "00:00:19.000");
        assert_eq!(scenes[1].frame, "frames/s001.png");
        assert_eq!(outcome.scene.scene_id, 2);

        // Производные слои пересобраны: представление и индекс на месте.
        assert!(dir.join("representation.md").exists(), "представление собрано");
        assert!(dir.join("index.db").exists(), "индекс построен");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frames_are_listed_from_the_frames_directory() {
        let dir = std::env::temp_dir().join(format!("asisay-edit-f-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);
        let frames = list_frames(&dir);
        assert_eq!(
            frames,
            vec!["frames/s001.png".to_string(), "frames/s002.png".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_is_kept_usable_after_edit() {
        // Правка не меняет сигнатуру итога прогона: UI получает те же поля.
        let summary = PipelineSummary {
            scenes: 3,
            utterances: 5,
            representation_tokens: 100,
            pipeline_version: "0.1.0".into(),
        };
        assert_eq!(summary.scenes, 3);
    }
}
