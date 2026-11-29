//! Отчёт о прогрессе пайплайна (REQ-00002).
//!
//! UI обязан показывать ход обработки по этапам, поэтому ядро сообщает о
//! прогрессе через колбэк. Колбэк один и тот же для CLI и UI: CLI его
//! игнорирует, UI — показывает.
//!
//! Колбэк вызывается из рабочих потоков слоёв OCR и ASR, поэтому он
//! защищён мьютексом (`ProgressSink`).

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::Stage;

/// Событие прогресса: что делает слой и сколько работы сделано.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Слой пайплайна.
    pub stage: Stage,
    /// Выполнено единиц работы: кадров, кусков речи.
    pub done: usize,
    /// Всего единиц работы; 0 — неизвестно.
    pub total: usize,
    /// Короткое описание текущего действия.
    pub detail: String,
}

impl Progress {
    /// Событие «слой начался»: работа в слое ещё не измеряется.
    pub fn started(stage: Stage, detail: impl Into<String>) -> Self {
        Self {
            stage,
            done: 0,
            total: 0,
            detail: detail.into(),
        }
    }

    /// Событие «слой завершён».
    pub fn finished(stage: Stage, detail: impl Into<String>) -> Self {
        Self {
            stage,
            done: 0,
            total: 0,
            detail: detail.into(),
        }
    }

    /// Событие «сделано `done` из `total`».
    pub fn step(stage: Stage, done: usize, total: usize, detail: impl Into<String>) -> Self {
        Self {
            stage,
            done,
            total,
            detail: detail.into(),
        }
    }
}

/// Приёмник событий прогресса.
///
/// Общий доступ из рабочих потоков: колбэк хранится за мьютексом.
pub type ProgressSink = Arc<Mutex<Box<dyn FnMut(Progress) + Send>>>;

/// Создать приёмник из колбэка.
pub fn sink<F>(callback: F) -> ProgressSink
where
    F: FnMut(Progress) + Send + 'static,
{
    Arc::new(Mutex::new(Box::new(callback)))
}

/// Сообщить о прогрессе.
///
/// Ошибка колбэка не должна ломать пайплайн: если колбэк заперт (паника в
/// нём), событие просто теряется — обработка продолжается.
pub fn emit(sink: &ProgressSink, progress: Progress) {
    if let Ok(mut callback) = sink.lock() {
        callback(progress);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn events_reach_the_callback() {
        let counter = Arc::new(AtomicUsize::new(0));
        let seen = counter.clone();
        let sink = sink(move |_progress| {
            seen.fetch_add(1, Ordering::Relaxed);
        });
        emit(&sink, Progress::started(Stage::Asr, "декод аудио"));
        emit(&sink, Progress::step(Stage::Asr, 1, 10, "распознавание"));
        emit(&sink, Progress::finished(Stage::Asr, "готово"));
        assert_eq!(counter.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn step_carries_the_counter() {
        let progress = Progress::step(Stage::FramesAndOcr, 3, 10, "OCR");
        assert_eq!(progress.done, 3);
        assert_eq!(progress.total, 10);
        assert_eq!(progress.stage, Stage::FramesAndOcr);
    }
}
