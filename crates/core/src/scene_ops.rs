//! Ручная разбивка и слияние сцен (REQ-00020).
//!
//! Операции живут в слое сцен (`scenes.jsonl`): меняются только границы, а
//! декод видео, детект сцен и ASR не повторяются (REQ-00009). Производные
//! слои — join и индекс — пересобираются, реплики перепривязываются по
//! действующему правилу join.
//!
//! **Идентификатор сцены** — начало сцены в миллисекундах от начала записи.
//! Он постоянен: не зависит от позиции в списке, не меняется при правке
//! границ, разбивке и слиянии и не переиспользуется после слияния —
//! иначе новая сцена подхватила бы артефакты удалённой.
//!
//! **Транзакционность.** Слой сцен перезаписывается только после успешной
//! пересборки: при сбое прежнее состояние возвращается на диск.
//!
//! **Кадры.** У каждой сцены после операции остаётся кадр и OCR-текст
//! (REQ-00005): кадр новой части перекадрируется из исходной записи, OCR по
//! нему считается точечно. Если исходная запись недоступна, операция
//! отклоняется с понятным сообщением — материала для кадра нет.

use std::path::Path;

use asisay_video_format::{format_timecode_ms, frame_rel_path, Scene};

use crate::pipeline::{self, RunParams};
use crate::scene::FfmpegTools;
use crate::PipelineError;

/// Ключ метаданных со списком снятых идентификаторов сцен.
pub const ARCHIVED_KEY: &str = "scenes.archived";

/// Итог разбивки сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitOutcome {
    /// Первая часть: исходная сцена с новым концом.
    pub first: Scene,
    /// Вторая часть: новая сцена со своим идентификатором и кадром.
    pub second: Scene,
    /// Сцен в представлении после пересборки.
    pub scenes: usize,
    /// Реплик в представлении после пересборки.
    pub utterances: usize,
    /// Объём представления, токенов.
    pub representation_tokens: usize,
}

/// Итог слияния сцен.
#[derive(Debug, Clone, PartialEq)]
pub struct MergeOutcome {
    /// Сцена после слияния.
    pub scene: Scene,
    /// Идентификатор снятой сцены — в архив, не переиспользуется.
    pub archived_id: u32,
    /// Сцен в представлении после пересборки.
    pub scenes: usize,
    /// Реплик в представлении после пересборки.
    pub utterances: usize,
    /// Объём представления, токенов.
    pub representation_tokens: usize,
}

/// Разбить сцену по моменту `at_ms` (REQ-00020).
///
/// Сцена `[t_start, t_end)` делится на `[t_start, t)` и `[t, t_end)`.
/// Вторая часть получает собственный идентификатор — начало в
/// миллисекундах — и свой кадр из исходной записи; идентификатор первой
/// части не меняется.
pub fn split_scene(
    out: &Path,
    scene_id: u32,
    at_ms: u64,
    video: &Path,
    params: &RunParams,
) -> Result<SplitOutcome, PipelineError> {
    let mut scenes = pipeline::read_scenes(out)?;
    if scenes.is_empty() {
        return Err(PipelineError::Invalid(
            "нет сцен для разбивки: слой сцен пуст".into(),
        ));
    }
    let position = scenes
        .iter()
        .position(|scene| scene.scene_id == scene_id)
        .ok_or_else(|| PipelineError::Invalid(format!("сцена не найдена: {scene_id}")))?;

    let source = scenes[position].clone();
    if at_ms <= source.t_start_ms || at_ms >= source.t_end_ms {
        return Err(PipelineError::Invalid(format!(
            "момент разбивки {at_ms} мс вне сцены {} ({} — {})",
            scene_id, source.t_start, source.t_end
        )));
    }

    // Исходная запись обязательна: кадр новой части брать неоткуда, а у
    // каждой сцены должен остаться свой кадр и свой OCR (REQ-00005).
    if !video.is_file() {
        return Err(PipelineError::Invalid(format!(
            "исходная запись недоступна: {} — разбивка отклоняется: кадр новой части брать неоткуда",
            video.display()
        )));
    }

    let new_id = u32::try_from(at_ms).map_err(|_| {
        PipelineError::Invalid(format!(
            "момент разбивки слишком поздний: {at_ms} мс — идентификатор сцены в миллисекундах не вмещается"
        ))
    })?;
    if scenes.iter().any(|scene| scene.scene_id == new_id) {
        return Err(PipelineError::Invalid(format!(
            "идентификатор сцены {new_id} уже занят: разбивка в эту точку невозможна"
        )));
    }

    // Кадр новой части: тот же конвейер, что и в слое кадров, — серый
    // бинаризованный кадр по времени момента разбивки.
    let tools = FfmpegTools::from_env();
    let video_meta = tools.probe(video)?;
    if video_meta.fps <= 0.0 {
        return Err(PipelineError::Invalid(format!(
            "некорректная частота кадров: {}",
            video_meta.fps
        )));
    }
    let index = ((at_ms as f64 / 1000.0) * video_meta.fps).round().max(0.0) as u64;
    crate::frame::extract::extract_scene_frames(
        video,
        &[new_id],
        &[index],
        video_meta.fps,
        video_meta.width,
        video_meta.height,
        &out.join("frames"),
        &tools,
        &params.frame,
    )?;

    // Точечный OCR по кадру новой части.
    let models = crate::frame::ocr::ensure_models(&crate::frame::ocr::models_dir())?;
    let engine = models.engine()?;
    let frame_path = out.join(frame_rel_path(new_id));
    let blocks = crate::frame::ocr::recognize(&engine, &frame_path)?;
    let ocr_text = crate::frame::ocr::blocks_to_text(&blocks);

    // Первая часть: исходная сцена с новым концом. Её идентификатор,
    // кадр и текст не меняются.
    let mut first = source.clone();
    first.t_end = format_timecode_ms(at_ms);
    first.t_end_ms = at_ms;
    first.normalize_times();

    // Вторая часть: новая сцена — свой идентификатор, свой кадр, свой OCR.
    let second = Scene {
        scene_id: new_id,
        t_start: format_timecode_ms(at_ms),
        t_end: source.t_end.clone(),
        t_start_ms: at_ms,
        t_end_ms: source.t_end_ms,
        frame: frame_rel_path(new_id),
        ocr_text,
        visual_desc: String::new(),
        utterances: Vec::new(),
        motion: source.motion.clone(),
        hash: String::new(),
        ..Default::default()
    };

    scenes[position] = first.clone();
    scenes.insert(position + 1, second.clone());

    let backup = Backup::take(out)?;
    pipeline::write_scenes(out, &scenes)?;
    let summary = match pipeline::rebuild_derived(out, params) {
        Ok(summary) => summary,
        Err(error) => {
            // Пересборка не удалась — состояние возвращается к прежнему.
            backup.restore(out);
            return Err(error);
        }
    };

    Ok(SplitOutcome {
        first,
        second,
        scenes: summary.scenes,
        utterances: summary.utterances,
        representation_tokens: summary.representation_tokens,
    })
}

/// Слить две соседние сцены (REQ-00020).
///
/// Слияние допускается только для сцен, следующих друг за другом по времени
/// (зазор 0): слияние с зазором или пересечением отклоняется с понятным
/// сообщением. Идентификатор слитой сцены — начало первой; идентификатор
/// второй уходит в архив и не переиспользуется.
pub fn merge_scenes(
    out: &Path,
    first_id: u32,
    second_id: u32,
    params: &RunParams,
) -> Result<MergeOutcome, PipelineError> {
    let mut scenes = pipeline::read_scenes(out)?;
    if scenes.is_empty() {
        return Err(PipelineError::Invalid(
            "нет сцен для слияния: слой сцен пуст".into(),
        ));
    }
    let first_position = scenes
        .iter()
        .position(|scene| scene.scene_id == first_id)
        .ok_or_else(|| PipelineError::Invalid(format!("сцена не найдена: {first_id}")))?;
    let second_position = scenes
        .iter()
        .position(|scene| scene.scene_id == second_id)
        .ok_or_else(|| PipelineError::Invalid(format!("сцена не найдена: {second_id}")))?;

    if first_position == second_position {
        return Err(PipelineError::Invalid(
            "слить сцену с самой собой нельзя".into(),
        ));
    }
    let (left, right) = if first_position < second_position {
        (first_position, second_position)
    } else {
        (second_position, first_position)
    };
    let first = scenes[left].clone();
    let second = scenes[right].clone();

    // Соседние по времени и без зазора: иначе слияние потеряло бы время
    // между сценами или перекрыло бы их.
    if right != left + 1 {
        return Err(PipelineError::Invalid(format!(
            "слияются только соседние сцены: между {} и {} есть другие сцены",
            first.scene_id, second.scene_id
        )));
    }
    if first.t_end_ms != second.t_start_ms {
        return Err(PipelineError::Invalid(format!(
            "слияние только без зазора: сцена {} кончается в {} мс, сцена {} начинается в {} мс",
            first.scene_id, first.t_end_ms, second.scene_id, second.t_start_ms
        )));
    }
    if first.t_end_ms <= first.t_start_ms || second.t_end_ms <= second.t_start_ms {
        return Err(PipelineError::Invalid(
            "некорректные границы сцен: слияние отклоняется".into(),
        ));
    }

    // Слитая сцена: идентификатор и кадр первой, конец — второй.
    let mut merged = first.clone();
    merged.t_end = second.t_end.clone();
    merged.t_end_ms = second.t_end_ms;
    merged.normalize_times();

    scenes[left] = merged.clone();
    scenes.remove(right);

    let backup = Backup::take(out)?;
    pipeline::write_scenes(out, &scenes)?;

    // Идентификатор снятой сцены уходит в архив: он больше не переиспользуется.
    let mut meta = pipeline::read_meta(out);
    let mut archived = archived_ids(&meta);
    if !archived.contains(&second.scene_id) {
        archived.push(second.scene_id);
    }
    archived.sort_unstable();
    meta.params.insert(
        ARCHIVED_KEY.to_string(),
        archived
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<String>>()
            .join(","),
    );
    pipeline::write_meta(out, &meta)?;

    let summary = match pipeline::rebuild_derived(out, params) {
        Ok(summary) => summary,
        Err(error) => {
            backup.restore(out);
            return Err(error);
        }
    };

    Ok(MergeOutcome {
        scene: merged,
        archived_id: second.scene_id,
        scenes: summary.scenes,
        utterances: summary.utterances,
        representation_tokens: summary.representation_tokens,
    })
}

/// Идентификаторы сцен, снятых слиянием: они не переиспользуются.
pub fn archived_ids(meta: &asisay_video_format::PipelineMeta) -> Vec<u32> {
    meta.params
        .get(ARCHIVED_KEY)
        .map(|raw| {
            raw.split(',')
                .filter_map(|part| part.trim().parse::<u32>().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Снимок состояния каталога для отката операции.
struct Backup {
    scenes: Option<Vec<u8>>,
    meta: Option<Vec<u8>>,
}

impl Backup {
    /// Снять снимок слоя сцен и метаданных.
    fn take(out: &Path) -> Result<Self, PipelineError> {
        Ok(Self {
            scenes: std::fs::read(out.join("scenes.jsonl")).ok(),
            meta: std::fs::read(out.join("meta.json")).ok(),
        })
    }

    /// Вернуть прежнее состояние.
    fn restore(&self, out: &Path) {
        if let Some(scenes) = &self.scenes {
            let _ = std::fs::write(out.join("scenes.jsonl"), scenes);
        }
        if let Some(meta) = &self.meta {
            let _ = std::fs::write(out.join("meta.json"), meta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(id: u32, start: &str, end: &str) -> Scene {
        let mut scene = Scene {
            scene_id: id,
            t_start: start.into(),
            t_end: end.into(),
            frame: frame_rel_path(id),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "0".into(),
            ..Default::default()
        };
        scene.normalize_times();
        scene
    }

    fn prepare(dir: &Path) {
        std::fs::create_dir_all(dir.join("frames")).expect("каталог кадров");
        pipeline::write_scenes(
            dir,
            &[
                scene(0, "00:00:00.000", "00:00:10.000"),
                scene(10_000, "00:00:10.000", "00:00:20.000"),
                scene(20_000, "00:00:20.000", "00:00:30.000"),
            ],
        )
        .expect("сцены записаны");
    }

    #[test]
    fn merge_rejects_a_gap_between_scenes() {
        let dir = std::env::temp_dir().join(format!("asisay-merge-gap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        // У второй сцены artificially сдвинут конец — между сценами зазор.
        let mut scenes = pipeline::read_scenes(&dir).expect("сцены");
        scenes[1].t_start = "00:00:12.000".into();
        scenes[1].normalize_times();
        pipeline::write_scenes(&dir, &scenes).expect("сцены");

        let err = merge_scenes(&dir, 0, 10_000, &RunParams::default()).expect_err("зазор");
        assert!(err.to_string().contains("зазор"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_joins_neighbouring_scenes_and_archives_the_second_id() {
        let dir = std::env::temp_dir().join(format!("asisay-merge-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let outcome = merge_scenes(&dir, 0, 10_000, &RunParams::default()).expect("слияние");
        assert_eq!(outcome.scene.scene_id, 0, "идентификатор — начало первой");
        assert_eq!(outcome.scene.t_end, "00:00:20.000");
        assert_eq!(outcome.archived_id, 10_000, "второй идентификатор в архив");

        let scenes = pipeline::read_scenes(&dir).expect("сцены");
        assert_eq!(scenes.len(), 2);
        let meta = pipeline::read_meta(&dir);
        assert!(archived_ids(&meta).contains(&10_000), "идентификатор не переиспользуется");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_rejects_non_neighbouring_scenes() {
        let dir = std::env::temp_dir().join(format!("asisay-merge-far-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let err = merge_scenes(&dir, 0, 20_000, &RunParams::default()).expect_err("не соседи");
        assert!(err.to_string().contains("соседние"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_is_rejected_without_the_source_recording() {
        let dir = std::env::temp_dir().join(format!("asisay-split-novideo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let err = split_scene(
            &dir,
            0,
            5_000,
            Path::new("нет-такой-записи.mp4"),
            &RunParams::default(),
        )
        .expect_err("записи нет");
        assert!(err.to_string().contains("исходная запись недоступна"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_is_rejected_outside_the_scene() {
        let dir = std::env::temp_dir().join(format!("asisay-split-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        prepare(&dir);

        let err = split_scene(&dir, 0, 15_000, Path::new("video.mp4"), &RunParams::default())
            .expect_err("момент вне сцены");
        assert!(err.to_string().contains("вне сцены"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
