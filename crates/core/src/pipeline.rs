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

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use asisay_video_format::{Cuts, PipelineMeta, Scene, SourceMeta, Transcript};

use crate::agent::config::AgentParams;
use crate::asr::AsrParams;
use crate::frame::FrameParams;
use crate::join::{JoinParams, JoinStats, Representation};
use crate::progress::{emit, Progress, ProgressSink};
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
    /// Параметры join'а и сборки представления.
    pub join: JoinParams,
    /// Параметры агента описаний сцен.
    pub agent: AgentParams,
    /// Выключенные сцены — «не распознавать» (REQ-00021).
    ///
    /// Разметка подаётся на вход прогона: выключенные сцены не проходят
    /// через распознавание, у них не создаются кадры, OCR и описание, и они
    /// не попадают в представление и поиск.
    pub cuts: Cuts,
}

impl Default for RunParams {
    fn default() -> Self {
        Self {
            detect: DetectParams::default(),
            frame: FrameParams::default(),
            asr: AsrParams::default(),
            join: JoinParams::default(),
            agent: AgentParams::default(),
            cuts: Cuts::default(),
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
    run_with_progress(video, out, stages, params, tools, None)
}

/// Выполнить слои `stages` и сообщать о прогрессе.
///
/// Колбэк прогресса вызывается на границах слоёв и внутри них — по кадрам
/// OCR и по кускам речи. UI показывает ход обработки по этапам (REQ-00002);
/// CLI колбэк не передаёт.
pub fn run_with_progress(
    video: &Path,
    out: &Path,
    stages: &[Stage],
    params: &RunParams,
    tools: &FfmpegTools,
    sink: Option<&ProgressSink>,
) -> Result<PipelineSummary, PipelineError> {
    fs::create_dir_all(out)?;
    fs::create_dir_all(out.join("frames"))?;

    // Ссылка на исходную запись и её параметры сохраняются в метаданных
    // (REQ-00019): без неё UI не знает, что играть, а ручная разбивка сцен
    // (REQ-00020) — откуда взять кадр для новой части. Пересборка слоёв
    // идёт с пустым путём — тогда ссылка в метаданных не трогается.
    let source = source_meta(video, tools);

    let mut scenes: Vec<Scene> = Vec::new();
    let mut transcript = Transcript::default();
    let mut detect_stats: Option<(u64, u64, u64)> = None;
    let mut join_stats: Option<JoinStats> = None;
    let mut representation_tokens: Option<usize> = None;
    let mut index_built = false;
    // Итог слоя описаний: пишется в метаданные (REQ-00009, REQ-00014).
    let mut desc_stats: Option<crate::agent::desc::DescStats> = None;
    // Опорные кадры сцен: идентификатор сцены → номер кадра в записи.
    // Привязка к идентификатору, а не к позиции: момент кадра сцены не
    // зависит от числа сцен (REQ-00020).
    let mut reference_indices: BTreeMap<u32, u64> = BTreeMap::new();

    for stage in stages {
        report(sink, Progress::started(*stage, stage.title()));
        match stage {
            Stage::SceneDetect => {
                let result = crate::scene::detect_with_tools(video, &params.detect, tools)?;
                detect_stats = Some((
                    result.frames_total,
                    result.frames_above_threshold,
                    result.scroll_candidates,
                ));
                // Опорный кадр сцены привязывается к её идентификатору
                // (REQ-00020): позиция сцены после разбивки меняется, а
                // момент кадра — нет.
                for (scene, index) in result.scenes.iter().zip(result.reference_indices.iter()) {
                    reference_indices.insert(scene.scene_id, *index);
                }
                scenes = result.scenes;
                // Выключенные сцены помечаются сразу после детекта: кадры,
                // OCR, описание и реплики для них не создаются (REQ-00021).
                crate::cuts::mark_scenes(&mut scenes, &params.cuts);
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
                // Кадр снимается для каждой сцены с известным опорным кадром;
                // имя файла — по идентификатору сцены (REQ-00020).
                let targets: Vec<(usize, u32, u64)> = scenes
                    .iter()
                    .enumerate()
                    // Выключенная сцена: кадр и OCR не создаются (REQ-00021).
                    .filter(|(_, scene)| !scene.disabled)
                    .filter_map(|(position, scene)| {
                        reference_indices
                            .get(&scene.scene_id)
                            .map(|index| (position, scene.scene_id, *index))
                    })
                    .collect();
                if targets.is_empty() {
                    // Все сцены выключены: кадров для них не создаётся
                    // (REQ-00021) — это не ошибка слоя.
                    report(sink, Progress::step(Stage::FramesAndOcr, 0, 0, "кадры не нужны"));
                } else {
                    let ids: Vec<u32> = targets.iter().map(|(_, id, _)| *id).collect();
                    let indices: Vec<u64> = targets.iter().map(|(_, _, index)| *index).collect();
                    crate::frame::extract::extract_scene_frames(
                        video,
                        &ids,
                        &indices,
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
                    // Имя файла кадра — по идентификатору сцены: запись сцены
                    // хранит путь `frames/sNNN.png` (от каталога результата),
                    // а слой OCR читает кадры из каталога `frames/` — путь
                    // строится по идентификатору, чтобы обе записи совпадали
                    // (REQ-00020).
                    let frames: Vec<(usize, String)> = targets
                        .iter()
                        .map(|(position, id, _)| {
                            (*position, asisay_video_format::frame_file_name(*id))
                        })
                        .collect();
                    let mut results = recognize_all(&engine, &out.join("frames"), &frames, sink)?;
                    for (position, blocks) in results.drain(..) {
                        let scene = &mut scenes[position];
                        scene.ocr_text = crate::frame::ocr::blocks_to_text(&blocks);
                        // Блоки с геометрией сохраняются: по ним выделенный
                        // фрагмент сопоставляется с уже распознанным текстом
                        // (REQ-00015).
                        scene.ocr_blocks = blocks;
                    }
                }
                write_scenes(out, &scenes)?;
            }
            Stage::Asr => {
                // Транскрипт генерируется пайплайном: декод аудио, VAD,
                // распознавание и диаризация — один прогон (REQ-00006,
                // REQ-00010).
                if scenes.is_empty() && out.join("scenes.jsonl").exists() {
                    scenes = read_scenes(out)?;
                }
                // Куски речи внутри выключенных сцен не распознаются
                // (REQ-00021) — это и есть основная экономия времени.
                let intervals = crate::cuts::cut_intervals(&scenes);
                transcript =
                    crate::asr::transcribe_with_cuts(video, &params.asr, tools, sink, &intervals)?;
                write_transcript(out, &transcript)?;
            }
            Stage::Join => {
                // Сцены и транскрипт читаются из файлов: слой join
                // пересобирается отдельно (REQ-00009).
                if scenes.is_empty() {
                    if !out.join("scenes.jsonl").exists() {
                        return Err(PipelineError::Invalid(
                            "нет сцен для join: сначала выполни слои детекта и кадров \
                             (--stages scene,frame)"
                                .into(),
                        ));
                    }
                    scenes = read_scenes(out)?;
                }
                if scenes.is_empty() {
                    return Err(PipelineError::Invalid(
                        "нет сцен для join: сначала выполни слои детекта и кадров \
                         (--stages scene,frame)"
                            .into(),
                    ));
                }
                if transcript.utterances.is_empty() {
                    transcript = read_transcript(out)?;
                }
                let stats = crate::join::attach_utterances(&mut scenes, &transcript);
                write_scenes(out, &scenes)?;
                let representation =
                    crate::join::build_representation(&scenes, &params.join);
                write_representation(out, &representation)?;
                join_stats = Some(stats);
                representation_tokens = Some(representation.tokens);
            }
            Stage::Index => {
                // Индекс строится по сценам и транскрипту: слой поиска
                // пересобирается отдельно (REQ-00009).
                if scenes.is_empty() {
                    scenes = read_scenes(out)?;
                }
                if transcript.utterances.is_empty() {
                    transcript = read_transcript(out)?;
                }
                let meta = read_meta(out);
                let index_path = out.join("index.db");
                crate::index::build_index(&scenes, &transcript, &meta, &index_path)?;
                index_built = true;
            }
            Stage::Desc => {
                // Слой описаний пересобирается отдельно от остальных: он
                // читает готовый слой сцен и кадры, декод, детект и OCR не
                // повторяются (REQ-00009, REQ-00014).
                if scenes.is_empty() {
                    scenes = read_scenes(out)?;
                }
                if scenes.is_empty() {
                    return Err(PipelineError::Invalid(
                        "нет сцен для описаний: сначала выполни слои детекта и кадров \
                         (--stages scene,frame)"
                            .into(),
                    ));
                }
                if transcript.utterances.is_empty() {
                    transcript = read_transcript(out)?;
                }
                let stats = crate::agent::desc::run_desc(out, &params.agent, &params.join, sink)?;
                if stats.skipped {
                    eprintln!("asisay-video: слой описаний пропущен: {}", stats.reason);
                } else {
                    for failure in &stats.failures {
                        eprintln!(
                            "asisay-video: сцена {}: описание не получено: {}",
                            failure.scene_id, failure.reason
                        );
                    }
                }
                desc_stats = Some(stats);
                // Сцены перечитываются: описания записаны на диск.
                scenes = read_scenes(out)?;
            }
        }
        report(sink, Progress::finished(*stage, stage.title()));

        // Метаданные пишутся после каждого слоя: если следующий слой
        // упадёт, состояние уже сохранено и слой можно пересобрать отдельно
        // (REQ-00009).
        write_state(
            out,
            params,
            detect_stats,
            join_stats.as_ref(),
            representation_tokens,
            index_built,
            desc_stats.as_ref(),
            &reference_indices,
            source.as_ref(),
        )?;
    }

    let meta = read_meta(out);
    write_transcript(out, &transcript)?;

    Ok(PipelineSummary {
        scenes: scenes.len(),
        utterances: transcript.utterances.len(),
        representation_tokens: representation_tokens.unwrap_or(0),
        pipeline_version: meta.pipeline_version,
    })
}

/// Сообщить о прогрессе, если колбэк задан.
fn report(sink: Option<&ProgressSink>, progress: Progress) {
    if let Some(sink) = sink {
        emit(sink, progress);
    }
}

/// Распознать текст на кадрах сцен — параллельно по кадрам.
///
/// Кадры независимы, а движок внутри распознаёт блоки сам (пул сессий
/// ONNX Runtime), поэтому параллелизм по кадрам и по блокам не смешивается:
/// каждый кадр обрабатывается целиком в своём потоке.
///
/// `frames` — пары «позиция сцены, имя файла кадра в каталоге `frames/`»:
/// имя однозначно задаётся идентификатором сцены (REQ-00020).
///
/// Возвращаются блоки с геометрией, а не готовый текст: текст склеивается
/// из них на месте, а геометрия нужна для сопоставления с выделенным
/// фрагментом (REQ-00015).
fn recognize_all(
    engine: &paddleocr_rs_onnx::OcrEngine,
    frames_dir: &Path,
    frames: &[(usize, String)],
    sink: Option<&ProgressSink>,
) -> Result<Vec<(usize, Vec<crate::frame::ocr::TextBlock>)>, PipelineError> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    let results: Mutex<Vec<Option<(usize, Vec<crate::frame::ocr::TextBlock>)>>> =
        Mutex::new((0..frames.len()).map(|_| None).collect());
    let errors: Mutex<Vec<PipelineError>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    let threads = crate::frame::extract::thread_count(frames.len());
    // Счётчик готовых кадров — по нему UI показывает ход OCR.
    let done = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let position = next.fetch_add(1, Ordering::Relaxed);
                    if position >= frames.len() {
                        break;
                    }
                    let (scene_position, frame) = &frames[position];
                    let path = frames_dir.join(frame);
                    match crate::frame::ocr::recognize(engine, &path) {
                        Ok(blocks) => {
                            results.lock().expect("счётчик результатов")[position] =
                                Some((*scene_position, blocks));
                            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                            report(
                                sink,
                                Progress::step(
                                    Stage::FramesAndOcr,
                                    finished,
                                    frames.len(),
                                    "OCR кадра",
                                ),
                            );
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
        .map(|item| item.unwrap_or((0, Vec::new())))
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
    join_stats: Option<&JoinStats>,
    representation_tokens: Option<usize>,
    index_built: bool,
    desc_stats: Option<&crate::agent::desc::DescStats>,
    reference_indices: &BTreeMap<u32, u64>,
    source: Option<&SourceMeta>,
) -> Result<(), PipelineError> {
    // Метаданные дополняются, а не пересоздаются: пересборка одного слоя
    // (например, join после правки сцен) не должна стирать статистику
    // детекта и список опорных кадров — по ним слои пересобираются отдельно
    // (REQ-00009).
    let mut meta = read_meta(out);
    if meta.pipeline_version.is_empty() {
        // Метаданные дополняются, а не пересоздаются: уже записанные поля
        // (например, архив снятых идентификаторов сцен) не теряются.
        let base = build_meta(&params.detect);
        meta.pipeline_version = base.pipeline_version;
        for (key, value) in base.params {
            meta.params.entry(key).or_insert(value);
        }
    }
    // Ссылка на исходную запись (REQ-00019). Пересборка слоёв идёт с пустым
    // путём — тогда записанная ранее ссылка не затирается.
    if let Some(source) = source {
        meta.source = Some(source.clone());
    }
    meta.params
        .insert("detect.frame".into(), format!(
            "{}x{}",
            params.detect.frame_width, params.detect.frame_height
        ));
    if let Some((total, above, scroll)) = detect_stats {
        meta.params.insert("detect.frames_total".into(), total.to_string());
        meta.params
            .insert("detect.frames_above_threshold".into(), above.to_string());
        meta.params
            .insert("detect.scroll_candidates".into(), scroll.to_string());
    }
    if !reference_indices.is_empty() {
        // Опорные кадры — по идентификатору сцены: слой кадров пересобирается
        // отдельно, а момент кадра сцены от числа сцен не зависит
        // (REQ-00009, REQ-00020).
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

    // Join: бюджет представления и итог привязки реплик (REQ-00007).
    meta.params.insert(
        "join.target_tokens".into(),
        params.join.target_tokens.to_string(),
    );
    if let Some(stats) = join_stats {
        meta.params
            .insert("join.utterances".into(), stats.utterances.to_string());
        meta.params
            .insert("join.attached".into(), stats.attached.to_string());
        meta.params.insert(
            "join.silent_scenes".into(),
            stats.silent_scenes.to_string(),
        );
        meta.params.insert(
            "join.spanning_utterances".into(),
            stats.spanning_utterances.to_string(),
        );
        meta.params.insert(
            "join.orphan_utterances".into(),
            stats.orphan_utterances.to_string(),
        );
    }
    if let Some(tokens) = representation_tokens {
        meta.params
            .insert("join.representation_tokens".into(), tokens.to_string());
    }
    if index_built {
        meta.params.insert("index.path".into(), "index.db".into());
        meta.params
            .insert("index.engine".into(), "sqlite_fts5".into());
    }
    // Слой описаний: модель и итог — по ним результат воспроизводим
    // (REQ-00009, REQ-00014).
    if let Some(stats) = desc_stats {
        meta.params
            .insert("desc.scenes".into(), stats.scenes.to_string());
        meta.params
            .insert("desc.described".into(), stats.described.to_string());
        meta.params.insert("desc.failed".into(), stats.failed.to_string());
        if let Some(model) = &stats.model {
            meta.models.insert("desc".into(), model.clone());
        }
    }
    write_meta(out, &meta)
}

/// Ссылка на исходную запись и её параметры (REQ-00019).
///
/// Пустой путь — пересборка слоёв по готовому каталогу: ссылка не читается и
/// не меняется. Ошибка probe не роняет прогон: слой сцен сам разберётся, а
/// ссылка просто не запишется.
fn source_meta(video: &Path, tools: &FfmpegTools) -> Option<SourceMeta> {
    if video.as_os_str().is_empty() {
        return None;
    }
    match tools.probe(video) {
        Ok(meta) => Some(SourceMeta {
            path: video.display().to_string(),
            duration_ms: (meta.duration * 1000.0).round().max(0.0) as u64,
            width: meta.width,
            height: meta.height,
            fps: meta.fps,
        }),
        Err(error) => {
            eprintln!("asisay-video: метаданные записи не прочитаны: {error}");
            None
        }
    }
}

/// Ссылка на исходную запись из метаданных результата (REQ-00019).
pub fn read_source(out: &Path) -> Option<SourceMeta> {
    read_meta(out).source
}

/// Метаданные представления: версия пайплайна и параметры слоёв.
pub fn build_meta(detect: &DetectParams) -> PipelineMeta {    let mut meta = PipelineMeta {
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
        // Числовые границы приводятся к таймкодам: расхождение строки и
        // числа невозможно (REQ-00020).
        let mut scene = scene.clone();
        scene.normalize_times();
        let line = serde_json::to_string(&scene)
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
        // Метка порядка байтов (BOM) в начале файла не должна ломать чтение:
        // файл мог быть перезаписан редактором или скриптом.
        let line = if n == 0 {
            line.trim_start_matches('\u{feff}')
        } else {
            line
        };
        let mut scene: Scene = serde_json::from_str(line)
            .map_err(|e| PipelineError::Io(format!("сцена в строке {}: {e}", n + 1)))?;
        // Артефакт, записанный до REQ-00020, числовых границ не содержит:
        // они восстанавливаются из таймкодов.
        scene.normalize_times();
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

/// Прочитать транскрипт из `transcript.json` (пустой, если файла нет).
pub fn read_transcript(out: &Path) -> Result<Transcript, PipelineError> {
    let path = out.join("transcript.json");
    if !path.exists() {
        return Ok(Transcript::default());
    }
    let content = fs::read_to_string(&path)?;
    serde_json::from_str(asisay_video_format::strip_bom(&content))
        .map_err(|e| PipelineError::Io(format!("разбор транскрипта: {e}")))
}

/// Записать компактное представление в `representation.md` (REQ-00007).
pub fn write_representation(
    out: &Path,
    representation: &Representation,
) -> Result<(), PipelineError> {
    let path = out.join("representation.md");
    fs::write(path, &representation.text)?;
    Ok(())
}

/// Прочитать метаданные из `meta.json` (пустые, если файла нет).
pub fn read_meta(out: &Path) -> PipelineMeta {
    let path = out.join("meta.json");
    let Ok(content) = fs::read_to_string(path) else {
        return PipelineMeta::default();
    };
    serde_json::from_str(asisay_video_format::strip_bom(&content)).unwrap_or_default()
}

/// Прочитать опорные кадры сцен из метаданных.
///
/// Нужно для пересборки слоя кадров отдельно от детекта (REQ-00009).
/// Опорные кадры привязаны к идентификатору сцены (REQ-00020); старый
/// формат — массив по позиции — читается по позициям сцен.
pub fn read_reference_indices(out: &Path) -> Result<BTreeMap<u32, u64>, PipelineError> {
    let meta = read_meta(out);
    let Some(raw) = meta.params.get("detect.reference_indices") else {
        return Ok(BTreeMap::new());
    };
    if let Ok(map) = serde_json::from_str::<BTreeMap<String, u64>>(raw) {
        return Ok(map
            .into_iter()
            .filter_map(|(id, index)| id.parse::<u32>().ok().map(|id| (id, index)))
            .collect());
    }
    if let Ok(list) = serde_json::from_str::<Vec<u64>>(raw) {
        let scenes = read_scenes(out).unwrap_or_default();
        let mut map = BTreeMap::new();
        for (position, index) in list.into_iter().enumerate() {
            if let Some(scene) = scenes.get(position) {
                map.insert(scene.scene_id, index);
            }
        }
        return Ok(map);
    }
    Err(PipelineError::Invalid(format!(
        "не разобран список опорных кадров: {raw}"
    )))
}

/// Пересобрать производные слои по готовому слою сцен.
///
/// Выполняются только join и индекс: декод видео, детект сцен, OCR и ASR не
/// повторяются (REQ-00009). Используется после правки сцен в UI
/// (REQ-00012): правка меняет слой сцен, а производные от него слои
/// пересобираются.
pub fn rebuild_derived(
    out: &Path,
    params: &RunParams,
) -> Result<crate::PipelineSummary, PipelineError> {
    let tools = crate::scene::FfmpegTools::from_env();
    run(
        Path::new(""),
        out,
        &[Stage::Join, Stage::Index],
        params,
        &tools,
    )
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
            t_start_ms: 0,
            t_end_ms: 10_000,
            frame: "frames/s000000001.png".into(),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "abc".into(),
            ..Default::default()
        }];
        write_scenes(&dir, &scenes).expect("сцены записаны");
        let back = read_scenes(&dir).expect("сцены прочитаны");
        assert_eq!(back, scenes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ocr_frame_file_matches_the_path_stored_in_the_scene() {
        // Слой OCR читает кадры из каталога `frames/`, а запись сцены хранит
        // путь `frames/sNNN.png` от каталога результата — обе записи должны
        // указывать на один и тот же файл (REQ-00020).
        let scene_id = 12_345u32;
        let relative = asisay_video_format::frame_rel_path(scene_id);
        let in_frames_dir =
            Path::new("frames").join(asisay_video_format::frame_file_name(scene_id));
        assert_eq!(Path::new(&relative), in_frames_dir);
    }
}
