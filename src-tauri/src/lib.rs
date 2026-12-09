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
//! - получать цветной кадр сцены по требованию (REQ-00017).
//!
//! Фронтенд — статические файлы (`ui/dist`): ни Node, ни Python в рантайме
//! не нужны (REQ-00003).

pub mod commands;
pub mod state;

use state::AppState;

/// Собрать и запустить приложение.
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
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
            commands::stages,
            commands::pipeline_version
        ])
        .run(tauri::generate_context!())
        .expect("не удалось запустить приложение asisay-video");
}
