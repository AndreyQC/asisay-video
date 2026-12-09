//! Команды интерфейса: запуск пайплайна, чтение сцен, поиск, правка сцены.
//!
//! Команды живут в отдельном модуле: макрос `#[tauri::command]` экспортирует
//! служебный макрос в корень крейта, и в корне крейта он конфликтует сам с
//! собой. В модуле конфликта нет.
//!
//! Логики обработки видео здесь нет — всё выполняет ядро
//! (`asisay-video-core`); UI только запрашивает результат (REQ-00002).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use asisay_video_core::edit::{self, SceneEdit};
use asisay_video_core::index;
use asisay_video_core::pipeline::{self, RunParams};
use asisay_video_core::progress::{self, Progress, ProgressSink, ProgressTracker};
use asisay_video_core::{Stage, PIPELINE_VERSION};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::state::AppState;

/// Событие прогресса пайплайна: UI слушает его и обновляет этапы.
pub const EVENT_PROGRESS: &str = "pipeline://progress";
/// Событие завершения прогона: payload — [`RunSummary`].
pub const EVENT_FINISHED: &str = "pipeline://finished";
/// Событие ошибки прогона: payload — строка с текстом ошибки.
pub const EVENT_FAILED: &str = "pipeline://failed";
/// Запрос на запуск пайплайна.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    /// Путь к видеозаписи.
    pub video: String,
    /// Каталог результата.
    pub out: String,
    /// Слои пайплайна; пусто — все слои.
    #[serde(default)]
    pub stages: Vec<String>,
    /// Термины домена для распознавания.
    #[serde(default)]
    pub asr_prompt: Option<String>,
    /// Бюджет представления, токенов.
    #[serde(default)]
    pub join_target_tokens: Option<usize>,
    /// Потоков распознавания.
    #[serde(default)]
    pub threads: Option<i32>,
}

/// Итог прогона для интерфейса.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    /// Сцен в представлении.
    pub scenes: usize,
    /// Реплик в транскрипте.
    pub utterances: usize,
    /// Объём представления, токенов (оценка).
    pub representation_tokens: usize,
    /// Версия пайплайна.
    pub pipeline_version: String,
}

/// Сцена для интерфейса: таймкоды, кадр, текст и реплики.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneView {
    /// Номер сцены.
    pub scene_id: u32,
    /// Начало сцены.
    pub t_start: String,
    /// Конец сцены.
    pub t_end: String,
    /// Кадр сцены — путь относительно каталога представления.
    pub frame: String,
    /// Цветной кадр сцены — путь относительно каталога представления
    /// (REQ-00017); пусто — цветной кадр не запрашивали.
    pub frame_color: Option<String>,
    /// Выделение сцены в координатах цветного кадра (REQ-00017): фактор
    /// апскейла берётся из `meta.json`.
    pub roi_color: Option<RoiView>,
    /// Распознанный текст кадра.
    pub ocr_text: String,
    /// Описание сцены.
    pub visual_desc: String,
    /// Привязанные реплики.
    pub utterances: Vec<UtteranceView>,
    /// Выделенный фрагмент кадра, если он задан (REQ-00015).
    pub roi: Option<RoiView>,
    /// Ручные результаты распознавания фрагмента (REQ-00015).
    pub ocr_regions: Vec<RegionView>,
}

/// Выделение на кадре сцены — пиксели файла кадра.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoiView {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl From<RoiView> for asisay_video_format::Roi {
    fn from(view: RoiView) -> Self {
        Self {
            x: view.x,
            y: view.y,
            width: view.width,
            height: view.height,
        }
    }
}

impl From<asisay_video_format::Roi> for RoiView {
    fn from(roi: asisay_video_format::Roi) -> Self {
        Self {
            x: roi.x,
            y: roi.y,
            width: roi.width,
            height: roi.height,
        }
    }
}

/// Ручной результат распознавания фрагмента для интерфейса.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionView {
    /// Выделение, к которому относится результат.
    pub roi: RoiView,
    /// Распознанный текст.
    pub text: String,
    /// Чем получен текст: локальный OCR или модель.
    pub engine: String,
    /// Уверенность движка; у модельного результата — пусто.
    pub confidence: Option<f32>,
    /// Дата получения результата.
    pub created: String,
}

/// Результат распознавания фрагмента для интерфейса.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionResultView {
    /// Выделение, к которому относится результат.
    pub roi: RoiView,
    /// Распознанный текст.
    pub text: String,
    /// Чем получен текст: локальный OCR или модель.
    pub engine: String,
    /// Уверенность движка; у модельного результата — пусто.
    pub confidence: Option<f32>,
    /// Дата получения результата.
    pub created: String,
}

/// Реплика для интерфейса.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UtteranceView {
    /// Спикер реплики.
    pub speaker: String,
    /// Текст реплики.
    pub text: String,
    /// Начало реплики.
    pub t_start: String,
    /// Конец реплики.
    pub t_end: String,
}

/// Найденный документ для интерфейса.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HitView {
    /// Номер сцены.
    pub scene_id: u32,
    /// Таймкод начала.
    pub t_start: String,
    /// Кадр сцены.
    pub frame: String,
    /// Фрагмент совпадения.
    pub snippet: String,
    /// Спикер; для текста кадра — пусто.
    pub speaker: String,
    /// `ocr` — текст кадра, `speech` — реплика.
    pub kind: String,
}

/// Итог правки сцены.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditResult {
    /// Сцена после правки.
    pub scene: SceneView,
    /// Сцен в представлении после пересборки.
    pub scenes: usize,
    /// Реплик в представлении после пересборки.
    pub utterances: usize,
    /// Объём представления после пересборки.
    pub representation_tokens: usize,
}

/// Слой пайплайна для интерфейса.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageView {
    /// Имя слоя для машинного чтения.
    pub slug: String,
    /// Название слоя.
    pub title: String,
}

/// Запустить пайплайн в фоне и сообщать о прогрессе событиями.
///
/// Прогон не блокирует интерфейс: он идёт в отдельном потоке, ход работ
/// приходит событиями (REQ-00002).
#[tauri::command]
pub fn start_run(app: AppHandle, request: RunRequest) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state
        .running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("обработка уже выполняется".to_string());
    }

    let video = PathBuf::from(&request.video);
    if !video.is_file() {
        state.running.store(false, Ordering::SeqCst);
        return Err(format!("файл не найден: {}", video.display()));
    }
    let out = PathBuf::from(&request.out);

    let stages = parse_stages(&request.stages)?;
    let params = build_params(&request);

    std::thread::spawn(move || {
        let result = run_with_events(&app, &video, &out, &stages, &params);
        app.state::<AppState>()
            .running
            .store(false, Ordering::SeqCst);
        match result {
            Ok(summary) => {
                let _ = app.emit(EVENT_FINISHED, summary);
            }
            Err(error) => {
                let _ = app.emit(EVENT_FAILED, error.to_string());
            }
        }
    });

    Ok(())
}

/// Выполнить пайплайн, отправляя прогресс в интерфейс.
fn run_with_events(
    app: &AppHandle,
    video: &Path,
    out: &Path,
    stages: &[Stage],
    params: &RunParams,
) -> Result<RunSummary, asisay_video_core::PipelineError> {
    let emitter = app.clone();
    // Трекер ядра считает проценты: UI получает то же состояние, что и CLI
    // (REQ-00013). Он живёт в замыкании колбэка — колбэк вызывается из
    // рабочих потоков слоёв OCR и ASR.
    let tracker = std::sync::Arc::new(std::sync::Mutex::new(ProgressTracker::new(stages)));
    let sink: ProgressSink = {
        let tracker = tracker.clone();
        progress::sink(move |event: Progress| {
            let view = match tracker.lock() {
                Ok(mut tracker) => tracker.update(&event),
                // Трекер занят — событие пропускаем, обработка не ломается.
                Err(_) => return,
            };
            let _ = emitter.emit(EVENT_PROGRESS, view);
        })
    };
    run_pipeline(video, out, stages, params, Some(&sink))
}

/// Выполнить пайплайн поверх ядра — тот же путь, что у CLI.
///
/// CLI и UI обязаны давать одинаковый результат (REQ-00002): и там, и там
/// работает это ядро, различаются только интерфейс и колбэк прогресса.
pub fn run_pipeline(
    video: &Path,
    out: &Path,
    stages: &[Stage],
    params: &RunParams,
    sink: Option<&ProgressSink>,
) -> Result<RunSummary, asisay_video_core::PipelineError> {
    let tools = asisay_video_core::scene::FfmpegTools::from_env();
    let summary = pipeline::run_with_progress(video, out, stages, params, &tools, sink)?;
    Ok(RunSummary {
        scenes: summary.scenes,
        utterances: summary.utterances,
        representation_tokens: summary.representation_tokens,
        pipeline_version: summary.pipeline_version,
    })
}

/// Прочитать сцены из каталога представления.
#[tauri::command]
pub fn load_scenes(out: String) -> Result<Vec<SceneView>, String> {
    let out = PathBuf::from(out);
    let scenes = pipeline::read_scenes(&out).map_err(|e| e.to_string())?;
    let upscale = frame_upscale(&out);
    Ok(scenes
        .iter()
        .map(|scene| scene_view(scene, upscale))
        .collect())
}

/// Найти по представлению: по тексту кадра и по транскрипту.
#[tauri::command]
pub fn search(
    out: String,
    query: String,
    speaker: Option<String>,
) -> Result<Vec<HitView>, String> {
    let index_path = PathBuf::from(&out).join("index.db");
    if !index_path.exists() {
        return Err(format!("индекс не найден: {}", index_path.display()));
    }
    let hits = index::search_with_speaker(&query, speaker.as_deref(), &index_path)
        .map_err(|e| e.to_string())?;
    Ok(hits
        .into_iter()
        .map(|hit| HitView {
            scene_id: hit.scene_id,
            t_start: hit.t_start,
            frame: hit.frame,
            snippet: hit.snippet,
            speaker: hit.speaker,
            kind: hit.kind,
        })
        .collect())
}

/// Спикеры записи — по ним строится фильтр поиска.
#[tauri::command]
pub fn speakers(out: String) -> Result<Vec<String>, String> {
    let index_path = PathBuf::from(&out).join("index.db");
    if !index_path.exists() {
        return Ok(Vec::new());
    }
    index::speakers(&index_path).map_err(|e| e.to_string())
}

/// Кадры, доступные для выбора в сцене.
#[tauri::command]
pub fn list_frames(out: String) -> Result<Vec<String>, String> {
    Ok(edit::list_frames(&PathBuf::from(out)))
}

/// Кадр как data-URL — так он показывается в интерфейсе без файловой
/// системы браузера.
#[tauri::command]
pub fn read_frame(out: String, frame: String) -> Result<String, String> {
    let path = edit::frame_path(&PathBuf::from(&out), &frame);
    let bytes = std::fs::read(&path).map_err(|e| format!("кадр не прочитан: {e}"))?;
    Ok(data_url(&bytes, &frame))
}

/// Цветной кадр сцены — по требованию (REQ-00017).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorFrameView {
    /// Сцена после получения кадра.
    pub scene: SceneView,
    /// Путь к кадру относительно каталога представления.
    pub frame: String,
    /// Кадр как data-URL — интерфейс показывает его без файловой системы.
    pub data_url: String,
    /// Выделение сцены в координатах цветного кадра (если есть).
    pub roi: Option<RoiView>,
}

/// Получить цветной кадр сцены по требованию (REQ-00017).
///
/// Кадр декодируется из видеозаписи по времени сцены — пайплайн заново не
/// прогоняется. Формат выбирает пользователь: `png` или `jpeg` (по
/// умолчанию JPEG q90). Сцена получает ссылку на свой цветной кадр
/// (`frame_color`), выделение — координаты в системе цветного кадра.
#[tauri::command]
pub fn color_frame(
    out: String,
    video: String,
    scene_id: u32,
    format: Option<String>,
) -> Result<ColorFrameView, String> {
    let out = PathBuf::from(out);
    let video = PathBuf::from(video);
    if !video.is_file() {
        return Err(format!("файл не найден: {}", video.display()));
    }

    let mut params = asisay_video_core::frame::color::ColorParams::default();
    if let Some(name) = format.as_deref() {
        if !name.trim().is_empty() {
            params.format = asisay_video_core::frame::color::ColorFormat::parse(name)
                .ok_or_else(|| {
                    format!("неизвестный формат цветного кадра: {name} (png | jpeg)")
                })?;
        }
    }

    let tools = asisay_video_core::scene::FfmpegTools::from_env();
    let outcomes = asisay_video_core::frame::color::color_frames(
        &out,
        &video,
        &[scene_id],
        &params,
        &tools,
    )
    .map_err(|e| e.to_string())?;
    let outcome = outcomes
        .into_iter()
        .next()
        .ok_or_else(|| "цветной кадр не получен".to_string())?;

    let path = edit::frame_path(&out, &outcome.relative);
    let bytes = std::fs::read(&path).map_err(|e| format!("кадр не прочитан: {e}"))?;
    Ok(ColorFrameView {
        scene: scene_view(&outcome.scene, frame_upscale(&out)),
        frame: outcome.relative.clone(),
        data_url: data_url(&bytes, &outcome.relative),
        roi: outcome.roi_color.map(RoiView::from),
    })
}

/// Кадр как data-URL: тип — по расширению (цветной кадр бывает JPEG).
fn data_url(bytes: &[u8], path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    let mime = if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else {
        "image/png"
    };
    format!("data:{mime};base64,{}", base64_encode(bytes))
}

/// Фактор апскейла кадра из метаданных — для пересчёта координат выделения
/// в систему цветного кадра (REQ-00017).
fn frame_upscale(out: &Path) -> Option<u32> {
    asisay_video_core::frame::color::upscale_from_meta(&pipeline::read_meta(out)).ok()
}

/// Править сцену: границы по времени и выбор кадра (REQ-00012).
///
/// Правка сохраняется в `scenes.jsonl`, после неё пересобираются индекс и
/// представление — без повторного декода видео, детекта сцен, OCR и ASR.
#[tauri::command]
pub fn update_scene(
    out: String,
    scene_id: u32,
    t_start: String,
    t_end: String,
    frame: Option<String>,
) -> Result<EditResult, String> {
    let out = PathBuf::from(out);
    let edit = SceneEdit {
        scene_id,
        t_start,
        t_end,
        frame,
    };
    let outcome =
        edit::apply_edit(&out, &edit, &RunParams::default()).map_err(|e| e.to_string())?;
    Ok(EditResult {
        scene: scene_view(&outcome.scene, frame_upscale(&out)),
        scenes: outcome.scenes,
        utterances: outcome.utterances,
        representation_tokens: outcome.representation_tokens,
    })
}

/// Распознать текст в выделенном фрагменте кадра (REQ-00015).
///
/// Выделение — в пикселях файла кадра сцены. Результат **не сохраняется**:
/// пользователь видит текст и решает, записывать ли его — сохранение это
/// отдельная команда. Модель получает кроп выделения, а не кадр целиком.
#[tauri::command]
pub fn recognize_region(
    out: String,
    scene_id: u32,
    roi: RoiView,
) -> Result<RegionResultView, String> {
    let out = PathBuf::from(out);
    let agent = asisay_video_core::agent::AgentParams::default();
    let outcome = asisay_video_core::region::recognize_scene(&out, scene_id, &roi.into(), &agent)
        .map_err(|e| e.to_string())?;
    Ok(region_view(&outcome))
}

/// Сохранить результат распознавания в сцену (REQ-00015).
///
/// Текст можно поправить вручную перед сохранением — тогда движок
/// записывается как `manual`. После сохранения пересобираются индекс и
/// представление: видео заново не декодируется.
#[tauri::command]
pub fn apply_region(
    out: String,
    scene_id: u32,
    roi: RoiView,
    text: String,
    engine: String,
    confidence: Option<f32>,
) -> Result<EditResult, String> {
    let out = PathBuf::from(out);
    if text.trim().is_empty() {
        return Err("текст фрагмента пуст".to_string());
    }
    let outcome = asisay_video_core::region::RegionOutcome {
        roi: roi.into(),
        text,
        engine,
        confidence,
        created: asisay_video_core::region::now_iso(),
    };
    let applied = asisay_video_core::region::apply(&out, scene_id, &outcome, &RunParams::default())
        .map_err(|e| e.to_string())?;
    Ok(EditResult {
        scene: scene_view(&applied.scene, frame_upscale(&out)),
        scenes: applied.scenes,
        utterances: applied.utterances,
        representation_tokens: applied.representation_tokens,
    })
}

/// Откатить ручной результат: сцена возвращает машинный текст (REQ-00015).
#[tauri::command]
pub fn rollback_region(out: String, scene_id: u32) -> Result<EditResult, String> {
    let out = PathBuf::from(out);
    let applied =
        asisay_video_core::region::rollback(&out, scene_id, &RunParams::default())
            .map_err(|e| e.to_string())?;
    Ok(EditResult {
        scene: scene_view(&applied.scene, frame_upscale(&out)),
        scenes: applied.scenes,
        utterances: applied.utterances,
        representation_tokens: applied.representation_tokens,
    })
}

/// Выбрать видеозапись в системном диалоге.
///
/// Диалог вызывается из Rust: JS-обвязки плагина в проекте нет — фронтенд
/// статический, Node в рантайме не нужен (REQ-00003).
#[tauri::command]
pub fn pick_video(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;

    let selected = app
        .dialog()
        .file()
        .set_title("Выберите видеозапись")
        .add_filter("Видео", &["mp4", "mov", "mkv", "webm", "avi"])
        .blocking_pick_file()?;
    Some(selected.to_string())
}

/// Выбрать каталог результата в системном диалоге.
#[tauri::command]
pub fn pick_out_dir(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;

    let selected = app
        .dialog()
        .file()
        .set_title("Выберите каталог результата")
        .blocking_pick_folder()?;
    Some(selected.to_string())
}

/// Слои пайплайна — интерфейс показывает их как этапы прогресса.
#[tauri::command]
pub fn stages() -> Vec<StageView> {
    Stage::ALL
        .into_iter()
        .map(|stage| StageView {
            slug: stage.slug().to_string(),
            title: stage.title().to_string(),
        })
        .collect()
}

/// Версия пайплайна.
#[tauri::command]
pub fn pipeline_version() -> String {
    PIPELINE_VERSION.to_string()
}

/// Разобрать список слоёв из запроса; пусто — все слои.
pub fn parse_stages(names: &[String]) -> Result<Vec<Stage>, String> {
    if names.is_empty() {
        return Ok(Stage::ALL.to_vec());
    }
    let mut stages = Vec::new();
    for name in names {
        let stage = Stage::from_slug(name.trim())
            .ok_or_else(|| format!("неизвестный слой: {name}"))?;
        stages.push(stage);
    }
    Ok(stages)
}

/// Параметры прогона из запроса.
pub fn build_params(request: &RunRequest) -> RunParams {
    let mut params = RunParams::default();
    if let Some(prompt) = &request.asr_prompt {
        if !prompt.trim().is_empty() {
            params.asr.initial_prompt = prompt.clone();
        }
    }
    if let Some(tokens) = request.join_target_tokens {
        if tokens >= 100 {
            params.join.target_tokens = tokens;
        }
    }
    if let Some(threads) = request.threads {
        if threads >= 1 {
            params.asr.num_threads = threads;
        }
    }
    params
}

/// Сцена ядра → сцена интерфейса.
///
/// `upscale` — фактор апскейла кадра из метаданных: по нему выделение
/// переводится из пикселей бинаризованного кадра в пиксели цветного
/// (REQ-00017).
fn scene_view(scene: &asisay_video_format::Scene, upscale: Option<u32>) -> SceneView {
    SceneView {
        scene_id: scene.scene_id,
        t_start: scene.t_start.clone(),
        t_end: scene.t_end.clone(),
        frame: scene.frame.clone(),
        frame_color: scene.frame_color.clone(),
        roi_color: scene.roi.map(|roi| {
            let factor = upscale.unwrap_or(1);
            RoiView::from(asisay_video_core::frame::color::map_roi_to_color(&roi, factor))
        }),
        ocr_text: scene.ocr_text.clone(),
        visual_desc: scene.visual_desc.clone(),
        utterances: scene
            .utterances
            .iter()
            .map(|utterance| UtteranceView {
                speaker: utterance.speaker.clone(),
                text: utterance.text.clone(),
                t_start: utterance.t_start.clone(),
                t_end: utterance.t_end.clone(),
            })
            .collect(),
        roi: scene.roi.map(RoiView::from),
        ocr_regions: scene
            .ocr_regions
            .iter()
            .map(|region| RegionView {
                roi: RoiView::from(region.roi),
                text: region.text.clone(),
                engine: region.engine.clone(),
                confidence: region.confidence,
                created: region.created.clone(),
            })
            .collect(),
    }
}

/// Результат ядра → результат интерфейса.
fn region_view(outcome: &asisay_video_core::region::RegionOutcome) -> RegionResultView {
    RegionResultView {
        roi: RoiView::from(outcome.roi),
        text: outcome.text.clone(),
        engine: outcome.engine.clone(),
        confidence: outcome.confidence,
        created: outcome.created.clone(),
    }
}

/// Закодировать байты в base64 — для передачи кадра в интерфейс.
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_stage_list_means_all_stages() {
        let stages = parse_stages(&[]).expect("слои разобраны");
        assert_eq!(stages.len(), Stage::ALL.len());
    }

    #[test]
    fn unknown_stage_is_rejected() {
        let err = parse_stages(&["nonsense".to_string()]).expect_err("слой неизвестен");
        assert!(err.contains("неизвестный слой"), "{err}");
    }

    #[test]
    fn stage_slugs_roundtrip() {
        for stage in Stage::ALL {
            assert_eq!(Stage::from_slug(stage.slug()), Some(stage));
        }
    }

    #[test]
    fn params_take_request_values() {
        let request = RunRequest {
            video: "video.mp4".into(),
            out: "out".into(),
            stages: vec![],
            asr_prompt: Some("XLSX|CSV".into()),
            join_target_tokens: Some(20_000),
            threads: Some(4),
        };
        let params = build_params(&request);
        assert_eq!(params.asr.initial_prompt, "XLSX|CSV");
        assert_eq!(params.join.target_tokens, 20_000);
        assert_eq!(params.asr.num_threads, 4);
    }

    #[test]
    fn invalid_params_are_ignored() {
        let request = RunRequest {
            video: "video.mp4".into(),
            out: "out".into(),
            stages: vec![],
            asr_prompt: Some("  ".into()),
            join_target_tokens: Some(10),
            threads: Some(0),
        };
        let params = build_params(&request);
        let default = RunParams::default();
        assert_eq!(params.asr.initial_prompt, default.asr.initial_prompt);
        assert_eq!(params.join.target_tokens, default.join.target_tokens);
        assert_eq!(params.asr.num_threads, default.asr.num_threads);
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn scene_view_carries_utterances() {
        let scene = asisay_video_format::Scene {
            scene_id: 7,
            t_start: "00:00:10.000".into(),
            t_end: "00:00:20.000".into(),
            frame: "frames/s007.png".into(),
            ocr_text: "текст".into(),
            visual_desc: String::new(),
            utterances: vec![asisay_video_format::Utterance {
                speaker: "S1".into(),
                text: "реплика".into(),
                t_start: "00:00:11.000".into(),
                t_end: "00:00:12.000".into(),
            }],
            motion: "static".into(),
            hash: "0".into(),
            ..Default::default()
        };
        let view = scene_view(&scene, Some(3));
        assert_eq!(view.scene_id, 7);
        assert_eq!(view.utterances.len(), 1);
        assert_eq!(view.utterances[0].speaker, "S1");
    }

    #[test]
    fn scene_view_carries_color_frame_and_mapped_selection() {
        // Сцена указывает на свой цветной кадр (REQ-00017), а выделение
        // отдаётся в координатах цветного кадра: бинаризованный кадр
        // втрое больше натурального.
        let scene = asisay_video_format::Scene {
            scene_id: 7,
            t_start: "00:00:10.000".into(),
            t_end: "00:00:20.000".into(),
            frame: "frames/s007.png".into(),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "0".into(),
            roi: Some(asisay_video_format::Roi {
                x: 300.0,
                y: 150.0,
                width: 600.0,
                height: 120.0,
            }),
            frame_color: Some("frames_color/s007.color.jpg".into()),
            ..Default::default()
        };
        let view = scene_view(&scene, Some(3));
        assert_eq!(
            view.frame_color.as_deref(),
            Some("frames_color/s007.color.jpg")
        );
        let roi = view
            .roi_color
            .expect("выделение в координатах цветного кадра");
        assert_eq!(roi.x, 100.0);
        assert_eq!(roi.y, 50.0);
        assert_eq!(roi.width, 200.0);
        assert_eq!(roi.height, 40.0);
    }

    #[test]
    fn selection_from_the_ui_reaches_the_core_unchanged() {
        // Фронтенд шлёт выделение в пикселях файла кадра: тот же словарь,
        // что у Roi в формате артефакта. Расхождение в именах полей тихо
        // ломало бы выделение — поэтому оно проверяется тестом.
        let json = r#"{"x":350.0,"y":1400.0,"width":4600.0,"height":700.0}"#;
        let roi: RoiView = serde_json::from_str(json).expect("выделение разобрано");
        assert_eq!(roi.x, 350.0);
        assert_eq!(roi.y, 1400.0);
        assert_eq!(roi.width, 4600.0);
        assert_eq!(roi.height, 700.0);

        let core: asisay_video_format::Roi = roi.into();
        assert_eq!(core.x, 350.0);
        assert_eq!(core.height, 700.0);
    }

    #[test]
    fn result_sent_to_the_ui_can_be_sent_back() {
        // Результат распознавания уходит в UI и возвращается при сохранении:
        // словарь выделения по дороге не должен меняться.
        let outcome = asisay_video_core::region::RegionOutcome {
            roi: asisay_video_format::Roi {
                x: 350.0,
                y: 1400.0,
                width: 4600.0,
                height: 700.0,
            },
            text: "Ручной текст".into(),
            engine: "paddleocr_rs_onnx".into(),
            confidence: Some(0.97),
            created: "2026-12-07T06:16:29Z".into(),
        };
        let view = region_view(&outcome);
        let json = serde_json::to_string(&view).expect("результат сериализован");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("результат разобран");
        assert_eq!(parsed["roi"]["x"], 350.0);
        assert_eq!(parsed["roi"]["width"], 4600.0);
        assert_eq!(parsed["text"], "Ручной текст");
        assert_eq!(parsed["engine"], "paddleocr_rs_onnx");

        // Обратный путь: UI присылает выделение тем же словарём.
        let back: RoiView =
            serde_json::from_str(&parsed["roi"].to_string()).expect("выделение разобрано");
        assert_eq!(back.width, 4600.0);
        assert_eq!(back.height, 700.0);
    }
}
