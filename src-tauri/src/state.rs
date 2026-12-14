//! Состояние приложения: признак того, что прогон уже идёт, и сервер,
//! который отдаёт запись (REQ-00019).

use std::sync::atomic::AtomicBool;

use crate::media::MediaServer;

/// Состояние приложения.
///
/// Флаг защищает от повторного запуска пайплайна, пока предыдущий ещё
/// работает. Сервер отдаёт интерфейсу подключённую запись и слушает только
/// `127.0.0.1`; если он не запустился, воспроизведение недоступно, а
/// остальные функции работают.
pub struct AppState {
    /// Идёт ли сейчас обработка.
    pub running: AtomicBool,
    /// Локальный сервер отдачи записи (REQ-00019); пусто — порт не получен.
    pub media: Option<MediaServer>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            running: AtomicBool::new(false),
            media: MediaServer::start(),
        }
    }
}
