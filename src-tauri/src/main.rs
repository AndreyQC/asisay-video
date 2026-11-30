//! Точка входа Tauri-приложения asisay-video.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    asisay_video_ui::run()
}
