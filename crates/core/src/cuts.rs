//! Выключенные сцены: разметка «не распознавать» и её применение (REQ-00021).
//!
//! Разметка лежит в `cuts.json` рядом с результатом: список сцен с пометкой
//! и, по желанию, причиной. Версия и состав выключки записываются в
//! `meta.json`, чтобы прогон помнил, по чему считал.
//!
//! **Применение — на всех слоях, которые сцена затрагивает:**
//!
//! - ASR: куски речи внутри выключенной сцены не распознаются;
//! - кадры и OCR выключенной сцены не создаются, описание не запрашивается;
//! - join и индекс: выключенные сцены и их реплики не попадают в
//!   представление и в поиск;
//! - артефакты выключенной сцены удаляются.
//!
//! **Два пути применения:**
//!
//! 1. до прогона — файл выключек подаётся на вход (`run --cuts cuts.json`);
//! 2. после прогона — выключка применяется к готовому каталогу: артефакты
//!    сцены удаляются, join и индекс пересобираются; повторный ASR не
//!    выполняется.
//!
//! **Что не экономится:** декод видео для детекта сцен — он проходит по всей
//! записи. Экономия времени детекта не заявляется.

use std::path::Path;

use asisay_video_format::{Cuts, Scene};

use crate::pipeline::{self, RunParams};
use crate::scene::FfmpegTools;
use crate::PipelineError;

/// Имя файла разметки рядом с результатом.
pub const CUTS_FILE: &str = "cuts.json";

/// Выключенная сцена в отчёте.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutScene {
    /// Идентификатор сцены.
    pub scene_id: u32,
    /// Начало сцены, таймкод.
    pub t_start: String,
    /// Конец сцены, таймкод.
    pub t_end: String,
    /// Длительность выключенного отрезка, мс.
    pub duration_ms: u64,
    /// Причина пометки; пусто — без причины.
    pub reason: String,
}

/// Отчёт применения выключки.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CutReport {
    /// Выключенные сцены.
    pub scenes: Vec<CutScene>,
    /// Суммарное выключенное время, мс.
    pub total_ms: u64,
    /// Сколько кадров не создано или удалено.
    pub frames_saved: usize,
    /// Оценка сэкономленных токенов представления.
    pub tokens_saved: usize,
    /// Сцены, которые не удалось вернуть в обработку: для этого нужна
    /// исходная запись.
    pub not_restored: Vec<u32>,
}

/// Прочитать разметку выключек (пустая, если файла нет).
pub fn read_cuts(out: &Path) -> Cuts {
    let path = out.join(CUTS_FILE);
    let Ok(content) = std::fs::read_to_string(path) else {
        return Cuts::default();
    };
    serde_json::from_str(asisay_video_format::strip_bom(&content)).unwrap_or_default()
}

/// Прочитать файл выключек по пути — для входа прогона (`run --cuts`).
pub fn read_cuts_file(path: &Path) -> Result<Cuts, PipelineError> {
    let content = std::fs::read_to_string(path).map_err(|e| {
        PipelineError::Io(format!(
            "файл выключек не прочитан: {}: {e}",
            path.display()
        ))
    })?;
    serde_json::from_str(asisay_video_format::strip_bom(&content)).map_err(|e| {
        PipelineError::Invalid(format!(
            "файл выключек не разобран: {}: {e}",
            path.display()
        ))
    })
}

/// Записать разметку выключек.
pub fn write_cuts(out: &Path, cuts: &Cuts) -> Result<(), PipelineError> {
    let path = out.join(CUTS_FILE);
    let json = serde_json::to_string_pretty(cuts)
        .map_err(|e| PipelineError::Io(format!("сериализация выключек: {e}")))?;
    std::fs::write(path, json)?;
    Ok(())
}

/// Пометить сцену как «не распознавать».
pub fn mark_cut(out: &Path, scene_id: u32, reason: &str) -> Result<(), PipelineError> {
    let mut cuts = read_cuts(out);
    cuts.mark(scene_id, reason);
    write_cuts(out, &cuts)
}

/// Снять пометку со сцены.
pub fn unmark_cut(out: &Path, scene_id: u32) -> Result<bool, PipelineError> {
    let mut cuts = read_cuts(out);
    let removed = cuts.unmark(scene_id);
    write_cuts(out, &cuts)?;
    Ok(removed)
}

/// Интервалы выключенных сцен, мс — по ним отбрасываются куски речи.
pub fn cut_intervals(scenes: &[Scene]) -> Vec<(u64, u64)> {
    scenes
        .iter()
        .filter(|scene| scene.disabled)
        .map(|scene| (scene.t_start_ms, scene.t_end_ms))
        .collect()
}

/// Применить выключку к готовому каталогу результата.
///
/// Артефакты выключенных сцен удаляются, join и индекс пересобираются;
/// повторный ASR не выполняется — это уже распознанный текст, его
/// достаточно отфильтровать. Снятые пометки возвращают сцену в обработку:
/// кадр и OCR пересчитываются, если доступна исходная запись.
pub fn apply_cuts(
    out: &Path,
    params: &RunParams,
    video: Option<&Path>,
) -> Result<CutReport, PipelineError> {
    let cuts = read_cuts(out);
    let mut scenes = pipeline::read_scenes(out)?;
    let mut report = CutReport::default();

    for scene in scenes.iter_mut() {
        if cuts.contains(scene.scene_id) {
            let reason = cuts.reason(scene.scene_id).unwrap_or_default().to_string();
            if !scene.disabled {
                // Артефакты выключенной сцены удаляются (REQ-00021).
                report.frames_saved += 1;
                remove_artifacts(out, scene);
            }
            // Оценка экономии токенов: текст сцены в представлении — примерно
            // четыре символа на токен.
            report.tokens_saved += scene.ocr_text.chars().count() / 4;
            scene.disabled = true;
            scene.ocr_text.clear();
            scene.visual_desc.clear();
            scene.utterances.clear();
            scene.roi = None;
            scene.ocr_regions.clear();
            scene.ocr_blocks.clear();
            report.total_ms += scene.t_end_ms.saturating_sub(scene.t_start_ms);
            report.scenes.push(CutScene {
                scene_id: scene.scene_id,
                t_start: scene.t_start.clone(),
                t_end: scene.t_end.clone(),
                duration_ms: scene.t_end_ms.saturating_sub(scene.t_start_ms),
                reason,
            });
        } else if scene.disabled {
            // Пометка снята — сцена возвращается в обработку.
            if restore_scene(out, scene, video, params)? {
                scene.disabled = false;
            } else {
                report.not_restored.push(scene.scene_id);
            }
        }
    }

    pipeline::write_scenes(out, &scenes)?;

    // Join и индекс пересобираются: выключенные сцены в них не попадают.
    pipeline::rebuild_derived(out, params)?;

    // Версия и состав выключки — в метаданные (REQ-00021).
    let mut meta = pipeline::read_meta(out);
    meta.params
        .insert("cuts.version".into(), cuts.version.to_string());
    meta.params.insert("cuts.count".into(), cuts.cuts.len().to_string());
    meta.params.insert(
        "cuts.scenes".into(),
        cuts.cuts
            .iter()
            .map(|cut| cut.scene_id.to_string())
            .collect::<Vec<String>>()
            .join(","),
    );
    pipeline::write_meta(out, &meta)?;

    Ok(report)
}

/// Удалить артефакты сцены: кадр и цветной кадр.
fn remove_artifacts(out: &Path, scene: &Scene) {
    if !scene.frame.is_empty() {
        let _ = std::fs::remove_file(out.join(&scene.frame));
    }
    if let Some(color) = &scene.frame_color {
        let _ = std::fs::remove_file(out.join(color));
    }
}

/// Вернуть сцену в обработку: кадр и OCR пересчитываются.
///
/// Без исходной записи кадр взять неоткуда — сцена остаётся выключенной, а
/// отчёт перечисляет её в `not_restored`.
fn restore_scene(
    out: &Path,
    scene: &mut Scene,
    video: Option<&Path>,
    params: &RunParams,
) -> Result<bool, PipelineError> {
    let Some(video) = video else {
        return Ok(false);
    };
    if !video.is_file() {
        return Ok(false);
    }

    let tools = FfmpegTools::from_env();
    let meta = tools.probe(video)?;
    if meta.fps <= 0.0 {
        return Err(PipelineError::Invalid(format!(
            "некорректная частота кадров: {}",
            meta.fps
        )));
    }
    let index = ((scene.t_start_ms as f64 / 1000.0) * meta.fps).round().max(0.0) as u64;
    crate::frame::extract::extract_scene_frames(
        video,
        &[scene.scene_id],
        &[index],
        meta.fps,
        meta.width,
        meta.height,
        &out.join("frames"),
        &tools,
        &params.frame,
    )?;

    let models = crate::frame::ocr::ensure_models(&crate::frame::ocr::models_dir())?;
    let engine = models.engine()?;
    let blocks = crate::frame::ocr::recognize(&engine, &out.join(&scene.frame))?;
    scene.ocr_text = crate::frame::ocr::blocks_to_text(&blocks);
    scene.ocr_blocks = blocks;
    scene.disabled = false;
    Ok(true)
}

/// Пометить сцены выключенными по разметке — слой сцен приводится в
/// соответствие с `cuts.json` (прогон до применения разметки).
pub fn mark_scenes(scenes: &mut [Scene], cuts: &Cuts) {
    for scene in scenes.iter_mut() {
        scene.disabled = cuts.contains(scene.scene_id);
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
            frame: asisay_video_format::frame_rel_path(id),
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

    #[test]
    fn cuts_are_marked_and_unmarked() {
        let mut cuts = Cuts::default();
        assert!(!cuts.contains(42));
        cuts.mark(42, "пауза");
        assert!(cuts.contains(42));
        assert_eq!(cuts.reason(42), Some("пауза"));
        assert!(cuts.unmark(42));
        assert!(!cuts.contains(42));
        assert!(!cuts.unmark(42));
    }

    #[test]
    fn intervals_of_disabled_scenes_are_collected() {
        let mut scenes = vec![
            scene(0, "00:00:00.000", "00:00:10.000"),
            scene(10_000, "00:00:10.000", "00:00:20.000"),
        ];
        scenes[1].disabled = true;
        assert_eq!(cut_intervals(&scenes), vec![(10_000, 20_000)]);
    }

    #[test]
    fn cuts_are_written_and_read_back() {
        let dir = std::env::temp_dir().join(format!("asisay-cuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("каталог");

        let mut cuts = Cuts::default();
        cuts.mark(1360000, "шум");
        write_cuts(&dir, &cuts).expect("запись");
        let back = read_cuts(&dir);
        assert!(back.contains(1360000));
        assert_eq!(back.reason(1360000), Some("шум"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn applying_cuts_disables_the_scene_and_clears_it() {
        let dir = std::env::temp_dir().join(format!("asisay-cuts-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("frames")).expect("каталог");
        let mut scene = scene(10_000, "00:00:10.000", "00:00:20.000");
        scene.ocr_text = "Заголовок слайда".into();
        pipeline::write_scenes(&dir, &[scene]).expect("сцены");

        let mut cuts = Cuts::default();
        cuts.mark(10_000, "пауза");
        write_cuts(&dir, &cuts).expect("выключки");

        let report = apply_cuts(&dir, &RunParams::default(), None).expect("применение");
        assert_eq!(report.scenes.len(), 1);
        assert_eq!(report.total_ms, 10_000);

        let scenes = pipeline::read_scenes(&dir).expect("сцены");
        assert!(scenes[0].disabled, "сцена выключена");
        assert!(scenes[0].ocr_text.is_empty(), "текст сцены очищен");
        let meta = pipeline::read_meta(&dir);
        assert_eq!(meta.params.get("cuts.count").map(String::as_str), Some("1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
