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
    /// Номер сцены — начало сцены в миллисекундах (REQ-00020).
    pub scene_id: u32,
    /// Начало сцены.
    pub t_start: String,
    /// Конец сцены.
    pub t_end: String,
    /// Начало сцены, мс от начала записи (REQ-00020).
    pub t_start_ms: u64,
    /// Конец сцены, мс от начала записи (REQ-00020).
    pub t_end_ms: u64,
    /// Сцена выключена — «не распознавать» (REQ-00021).
    pub disabled: bool,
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

/// Источник записи для воспроизведения (REQ-00019).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaView {
    /// Адрес записи для `<video>`; пусто — играть нечем.
    pub url: String,
    /// Путь к записи на диске.
    pub path: String,
    /// Длительность записи, мс.
    pub duration_ms: u64,
    /// Ширина кадра, пиксели.
    pub width: u32,
    /// Высота кадра, пиксели.
    pub height: u32,
    /// Частота кадров.
    pub fps: f64,
    /// Запись доступна для воспроизведения.
    pub available: bool,
    /// Почему запись недоступна; пусто — всё в порядке.
    pub error: String,
}

impl MediaView {
    /// Запись недоступна — с понятным сообщением.
    fn unavailable(path: &str, error: String) -> Self {
        Self {
            url: String::new(),
            path: path.to_string(),
            duration_ms: 0,
            width: 0,
            height: 0,
            fps: 0.0,
            available: false,
            error,
        }
    }
}

/// Запись для воспроизведения: из метаданных результата (REQ-00019).
///
/// Ссылка на запись лежит в `meta.json`: она переживает перезапуск
/// интерфейса, прогон заново не нужен. Если файл перемещён или удалён —
/// интерфейс получает понятное сообщение и может указать запись вручную
/// (команда `set_media`); остальные функции при этом работают.
#[tauri::command]
pub fn media_source(app: AppHandle, out: String) -> MediaView {
    let out = PathBuf::from(out);
    let Some(source) = pipeline::read_source(&out) else {
        return MediaView::unavailable(
            "",
            "в метаданных нет ссылки на запись — укажите файл вручную".to_string(),
        );
    };

    let path = PathBuf::from(&source.path);
    if !path.is_file() {
        return MediaView::unavailable(
            &source.path,
            format!("запись не найдена: {}", path.display()),
        );
    }

    if let Err(error) = set_media_source(&app, &path) {
        return MediaView::unavailable(&source.path, error);
    }

    MediaView {
        url: media_url(&app),
        path: source.path,
        duration_ms: source.duration_ms,
        width: source.width,
        height: source.height,
        fps: source.fps,
        available: true,
        error: String::new(),
    }
}

/// Указать запись вручную (REQ-00019).
///
/// Путь и параметры записи записываются в `meta.json` — ссылка переживает
/// перезапуск интерфейса. Файл читается `ffprobe`: длительность, разрешение
/// и частота кадров нужны плееру и таймлайну.
#[tauri::command]
pub fn set_media(app: AppHandle, out: String, path: String) -> MediaView {
    let out = PathBuf::from(out);
    let path = PathBuf::from(path);
    if !path.is_file() {
        return MediaView::unavailable(
            &path.display().to_string(),
            format!("файл не найден: {}", path.display()),
        );
    }

    let tools = asisay_video_core::scene::FfmpegTools::from_env();
    let meta = match tools.probe(&path) {
        Ok(meta) => meta,
        Err(error) => {
            return MediaView::unavailable(
                &path.display().to_string(),
                format!("запись не прочитана: {error}"),
            )
        }
    };

    let source = asisay_video_format::SourceMeta {
        path: path.display().to_string(),
        duration_ms: (meta.duration * 1000.0).round().max(0.0) as u64,
        width: meta.width,
        height: meta.height,
        fps: meta.fps,
    };
    // Запись выбирают до первого прогона (REQ-00022) — каталога результата
    // может ещё не быть, а ссылка на запись переживает перезапуск только в
    // его `meta.json`.
    if let Err(error) = std::fs::create_dir_all(&out) {
        return MediaView::unavailable(
            &source.path,
            format!("каталог результата не создан: {error}"),
        );
    }
    let mut pipeline_meta = pipeline::read_meta(&out);
    pipeline_meta.source = Some(source.clone());
    if let Err(error) = pipeline::write_meta(&out, &pipeline_meta) {
        return MediaView::unavailable(&source.path, error.to_string());
    }

    if let Err(error) = set_media_source(&app, &path) {
        return MediaView::unavailable(&source.path, error);
    }

    MediaView {
        url: media_url(&app),
        path: source.path,
        duration_ms: source.duration_ms,
        width: source.width,
        height: source.height,
        fps: source.fps,
        available: true,
        error: String::new(),
    }
}

/// Подключить запись к серверу отдачи — её получит плеер.
fn set_media_source(app: &AppHandle, path: &Path) -> Result<(), String> {
    let state = app.state::<AppState>();
    state
        .media
        .as_ref()
        .ok_or_else(|| "локальный сервер отдачи записи не запущен".to_string())?
        .set_source(path.to_path_buf())
}

/// Адрес записи для плеера; пусто — сервер отдачи не запущен.
fn media_url(app: &AppHandle) -> String {
    app.state::<AppState>()
        .media
        .as_ref()
        .map(|server| server.url())
        .unwrap_or_default()
}

/// Слой сцен каталога результата для интерфейса (REQ-00022).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneLayerView {
    /// Сцен в `scenes.jsonl`; 0 — файла нет или он не читается.
    pub scenes: usize,
    /// Сцены посчитаны по той же записи, что выбрана сейчас.
    pub same_recording: bool,
}

/// Слой сцен каталога результата (REQ-00022).
///
/// По нему интерфейс решает, что выполнит «Обработать»: если в каталоге
/// уже лежат сцены **этой** записи — обработка продолжает с этапа кадров,
/// а детект сцен не повторяется (ручные правки сцен не затираются); иначе —
/// полный прогон, как раньше.
#[tauri::command]
pub fn scene_layer(out: String, video: String) -> SceneLayerView {
    scene_layer_of(&PathBuf::from(out), &video)
}

fn scene_layer_of(out: &Path, video: &str) -> SceneLayerView {
    let scenes = pipeline::read_scenes(out)
        .map(|scenes| scenes.len())
        .unwrap_or(0);
    let same_recording = scenes > 0
        && pipeline::read_source(out)
            .is_some_and(|source| same_recording_path(&source.path, video));
    SceneLayerView {
        scenes,
        same_recording,
    }
}

/// Один и тот же файл записи: путь в метаданных может отличаться от
/// выбранного в форме регистром, разделителями и лишним слэшем в конце.
fn same_recording_path(left: &str, right: &str) -> bool {
    fn normalize(value: &str) -> String {
        let mut normalized = String::with_capacity(value.len());
        for (position, ch) in value.trim().chars().enumerate() {
            let slash = if ch == '\\' { '/' } else { ch };
            // Два слэша в начале — сетевой путь (`\\server\share`), внутри —
            // повтор, он ничего не значит.
            if slash == '/' && position > 1 && normalized.ends_with('/') {
                continue;
            }
            normalized.push(slash);
        }
        while normalized.len() > 1 && normalized.ends_with('/') {
            normalized.pop();
        }
        normalized.to_lowercase()
    }
    !left.trim().is_empty() && normalize(left) == normalize(right)
}

/// Итог разбивки сцены для интерфейса (REQ-00020).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitResult {
    /// Первая часть сцены.
    pub first: SceneView,
    /// Вторая часть сцены — со своим идентификатором и кадром.
    pub second: SceneView,
    /// Сцен в представлении после пересборки.
    pub scenes: usize,
    /// Реплик в представлении после пересборки.
    pub utterances: usize,
    /// Объём представления после пересборки.
    pub representation_tokens: usize,
}

/// Разбить сцену по моменту (REQ-00020).
///
/// Момент — в миллисекундах от начала записи. Исходная запись нужна для
/// кадра новой части: если её нет, операция отклоняется с понятным
/// сообщением.
#[tauri::command]
pub fn split_scene(
    out: String,
    scene_id: u32,
    at_ms: u64,
    video: Option<String>,
) -> Result<SplitResult, String> {
    let out = PathBuf::from(out);
    let video = resolve_video(&out, video)?;
    let outcome = asisay_video_core::scene_ops::split_scene(
        &out,
        scene_id,
        at_ms,
        &video,
        &RunParams::default(),
    )
    .map_err(|e| e.to_string())?;
    let upscale = frame_upscale(&out);
    Ok(SplitResult {
        first: scene_view(&outcome.first, upscale),
        second: scene_view(&outcome.second, upscale),
        scenes: outcome.scenes,
        utterances: outcome.utterances,
        representation_tokens: outcome.representation_tokens,
    })
}

/// Итог слияния сцен для интерфейса (REQ-00020).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeResult {
    /// Сцена после слияния.
    pub scene: SceneView,
    /// Идентификатор снятой сцены — в архив, не переиспользуется.
    pub archived_id: u32,
    /// Сцен в представлении после пересборки.
    pub scenes: usize,
    /// Реплик в представлении после пересборки.
    pub utterances: usize,
    /// Объём представления после пересборки.
    pub representation_tokens: usize,
}

/// Слить две соседние по времени сцены (REQ-00020).
#[tauri::command]
pub fn merge_scenes(
    out: String,
    first_id: u32,
    second_id: u32,
) -> Result<MergeResult, String> {
    let out = PathBuf::from(out);
    let outcome = asisay_video_core::scene_ops::merge_scenes(
        &out,
        first_id,
        second_id,
        &RunParams::default(),
    )
    .map_err(|e| e.to_string())?;
    Ok(MergeResult {
        scene: scene_view(&outcome.scene, frame_upscale(&out)),
        archived_id: outcome.archived_id,
        scenes: outcome.scenes,
        utterances: outcome.utterances,
        representation_tokens: outcome.representation_tokens,
    })
}

/// Выключенная сцена в отчёте (REQ-00021).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CutSceneView {
    /// Идентификатор сцены.
    pub scene_id: u32,
    /// Начало сцены.
    pub t_start: String,
    /// Конец сцены.
    pub t_end: String,
    /// Длительность выключенного отрезка, мс.
    pub duration_ms: u64,
    /// Причина пометки.
    pub reason: String,
}

/// Отчёт применения выключек для интерфейса (REQ-00021).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CutReportView {
    /// Выключенные сцены.
    pub scenes: Vec<CutSceneView>,
    /// Суммарное выключенное время, мс.
    pub total_ms: u64,
    /// Сколько кадров не создано или удалено.
    pub frames_saved: usize,
    /// Оценка сэкономленных токенов представления.
    pub tokens_saved: usize,
    /// Сцены, которые не удалось вернуть в обработку: нужна исходная запись.
    pub not_restored: Vec<u32>,
}

/// Пометить сцену «не распознавать» или снять пометку (REQ-00021).
///
/// Пометка пишется в `cuts.json` рядом с результатом и сразу применяется:
/// артефакты выключенной сцены удаляются, join и индекс пересобираются.
#[tauri::command]
pub fn set_cut(
    out: String,
    scene_id: u32,
    enabled: bool,
    reason: Option<String>,
    video: Option<String>,
) -> Result<CutReportView, String> {
    let out = PathBuf::from(out);
    if enabled {
        asisay_video_core::cuts::mark_cut(&out, scene_id, reason.as_deref().unwrap_or(""))
            .map_err(|e| e.to_string())?;
    } else {
        asisay_video_core::cuts::unmark_cut(&out, scene_id).map_err(|e| e.to_string())?;
    }

    let video = resolve_video(&out, video)?;
    let report =
        asisay_video_core::cuts::apply_cuts(&out, &RunParams::default(), Some(&video))
            .map_err(|e| e.to_string())?;
    Ok(CutReportView {
        scenes: report
            .scenes
            .iter()
            .map(|scene| CutSceneView {
                scene_id: scene.scene_id,
                t_start: scene.t_start.clone(),
                t_end: scene.t_end.clone(),
                duration_ms: scene.duration_ms,
                reason: scene.reason.clone(),
            })
            .collect(),
        total_ms: report.total_ms,
        frames_saved: report.frames_saved,
        tokens_saved: report.tokens_saved,
        not_restored: report.not_restored,
    })
}

/// Разметка выключек для интерфейса (REQ-00021).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CutsView {
    /// Версия формата разметки.
    pub version: u32,
    /// Помеченные сцены.
    pub cuts: Vec<CutSceneView>,
}

/// Показать разметку выключек (REQ-00021).
#[tauri::command]
pub fn list_cuts(out: String) -> CutsView {
    let out = PathBuf::from(out);
    let cuts = asisay_video_core::cuts::read_cuts(&out);
    let scenes = pipeline::read_scenes(&out).unwrap_or_default();
    CutsView {
        version: cuts.version,
        cuts: cuts
            .cuts
            .iter()
            .map(|cut| {
                let scene = scenes.iter().find(|scene| scene.scene_id == cut.scene_id);
                CutSceneView {
                    scene_id: cut.scene_id,
                    t_start: scene
                        .map(|scene| scene.t_start.clone())
                        .unwrap_or_default(),
                    t_end: scene.map(|scene| scene.t_end.clone()).unwrap_or_default(),
                    duration_ms: scene
                        .map(|scene| scene.t_end_ms.saturating_sub(scene.t_start_ms))
                        .unwrap_or_default(),
                    reason: cut.reason.clone(),
                }
            })
            .collect(),
    }
}

/// Исходная запись: из запроса или из метаданных результата (REQ-00019).
///
/// Без записи разбивка отклоняется — кадр новой части брать неоткуда.
fn resolve_video(out: &Path, video: Option<String>) -> Result<PathBuf, String> {
    if let Some(video) = video {
        let path = PathBuf::from(video);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!("файл не найден: {}", path.display()));
    }
    let meta = pipeline::read_meta(out);
    match meta.source {
        Some(source) => {
            let path = PathBuf::from(source.path);
            if path.is_file() {
                Ok(path)
            } else {
                Err(format!("исходная запись не найдена: {}", path.display()))
            }
        }
        None => Err("исходная запись не указана: укажите файл записи".to_string()),
    }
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
        t_start_ms: scene.t_start_ms,
        t_end_ms: scene.t_end_ms,
        disabled: scene.disabled,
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

    #[test]
    fn one_recording_is_recognized_ignoring_case_and_separators() {
        // Ссылка в `meta.json` записана тем видом пути, каким запись выбрали
        // в прошлый раз; сейчас её могли выбрать иначе (REQ-00022).
        assert!(same_recording_path(
            r"D:\Donwloads_dump\Record.webm",
            "D:/Donwloads_dump/Record.webm"
        ));
        assert!(same_recording_path(
            "d:/donwloads_dump//record.webm/",
            "D:\\Donwloads_dump\\Record.WEBM"
        ));
        assert!(same_recording_path(
            r"\\server\share\record.mp4",
            "//server/share/record.mp4"
        ));
        assert!(!same_recording_path(
            "D:/Donwloads_dump/Record.webm",
            "D:/Donwloads_dump/Other.webm"
        ));
        assert!(!same_recording_path("", "D:/Donwloads_dump/Record.webm"));
        assert!(!same_recording_path("   ", "   "));
    }

    #[test]
    fn scene_layer_is_recognized_only_for_the_same_recording() {
        // «Обработать» продолжает с кадров только тогда, когда в каталоге
        // лежат сцены той записи, что выбрана сейчас (REQ-00022).
        let dir = std::env::temp_dir().join(format!("asisay-scene-layer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let video = dir.join("record.mp4");
        assert_eq!(
            scene_layer_of(&dir, &video.display().to_string()),
            SceneLayerView {
                scenes: 0,
                same_recording: false
            },
            "без каталога результата слой пуст"
        );

        std::fs::create_dir_all(dir.join("other")).expect("каталог создан");
        assert_eq!(
            scene_layer_of(&dir.join("other"), &video.display().to_string()),
            SceneLayerView {
                scenes: 0,
                same_recording: false
            },
            "пустой каталог результата — полный прогон"
        );

        std::fs::create_dir_all(&dir).expect("каталог создан");
        let scenes = vec![
            asisay_video_format::Scene {
                scene_id: 0,
                t_start: "00:00:00.000".into(),
                t_end: "00:00:10.000".into(),
                t_start_ms: 0,
                t_end_ms: 10_000,
                ..Default::default()
            },
            asisay_video_format::Scene {
                scene_id: 10_000,
                t_start: "00:00:10.000".into(),
                t_end: "00:00:25.000".into(),
                t_start_ms: 10_000,
                t_end_ms: 25_000,
                ..Default::default()
            },
        ];
        pipeline::write_scenes(&dir, &scenes).expect("сцены записаны");
        let mut meta = pipeline::build_meta(&asisay_video_core::scene::DetectParams::default());
        meta.source = Some(asisay_video_format::SourceMeta {
            path: format!(r"{}", video.display()).replace('/', "\\"),
            duration_ms: 25_000,
            width: 1920,
            height: 1080,
            fps: 16.0,
        });
        pipeline::write_meta(&dir, &meta).expect("метаданные записаны");

        assert_eq!(
            scene_layer_of(&dir, &format!("{}", video.display()).replace('\\', "/")),
            SceneLayerView {
                scenes: 2,
                same_recording: true
            },
            "сцены этой записи — обработка продолжает с кадров"
        );
        assert_eq!(
            scene_layer_of(&dir, &dir.join("another.mp4").display().to_string()),
            SceneLayerView {
                scenes: 2,
                same_recording: false
            },
            "сцены другой записи — полный прогон"
        );

        std::fs::write(dir.join("scenes.jsonl"), "{не сцена").expect("файл испорчен");
        assert_eq!(
            scene_layer_of(&dir, &video.display().to_string()),
            SceneLayerView {
                scenes: 0,
                same_recording: false
            },
            "не читаемый слой сцен считается пустым"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
