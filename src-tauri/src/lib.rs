//! Tauri-приложение asisay-video: графический интерфейс пайплайна.
//!
//! UI — оболочка над тем же ядром, что и CLI (REQ-00002, REQ-00003):
//! вся обработка видео выполняется в `asisay-video-core`, в UI нет
//! собственной логики обработки.
//!
//! Что умеет приложение:
//!
//! - запустить пайплайн и показывать прогресс по этапам;
//! - показать список сцен: кадр, распознанный текст, привязанные реплики;
//! - искать по представлению с переходом к сцене;
//! - править сцену: границы по времени и выбор кадра (REQ-00012);
//! - получать цветной кадр сцены по требованию (REQ-00017);
//! - воспроизводить исходную запись с позиции и со звуком (REQ-00019).
//!
//! Фронтенд — статические файлы (`ui/dist`): ни Node, ни Python в рантайме
//! не нужны (REQ-00003).

pub mod commands;
pub mod media;
pub mod state;

use state::AppState;
use tauri::Manager;

/// Собрать и запустить приложение.
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        // Локальный протокол отдачи исходной записи (REQ-00019): файл
        // отдаётся как есть, с поддержкой range-запросов — перемотка не
        // перечитывает запись целиком.
        .register_asynchronous_uri_scheme_protocol(media::SCHEME, |ctx, request, responder| {
            let source = ctx
                .app_handle()
                .state::<AppState>()
                .media
                .lock()
                .ok()
                .and_then(|slot| slot.clone());
            std::thread::spawn(move || {
                let response = match source {
                    Some(source) => media::serve(&source, &request),
                    None => media::error_response("запись не выбрана"),
                };
                responder.respond(response);
            });
        })
        .invoke_handler(tauri::generate_handler![
            commands::start_run,
            commands::load_scenes,
            commands::search,
            commands::speakers,
            commands::list_frames,
            commands::read_frame,
            commands::color_frame,
            commands::update_scene,
            commands::recognize_region,
            commands::apply_region,
            commands::rollback_region,
            commands::pick_video,
            commands::pick_out_dir,
            commands::media_source,
            commands::set_media,
            commands::split_scene,
            commands::merge_scenes,
            commands::set_cut,
            commands::list_cuts,
            commands::stages,
            commands::pipeline_version
        ])
        .run(tauri::generate_context!())
        .expect("не удалось запустить приложение asisay-video");
}
