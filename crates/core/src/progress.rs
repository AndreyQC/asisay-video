//! Отчёт о прогрессе пайплайна (REQ-00002, REQ-00013).
//!
//! UI обязан показывать ход обработки по этапам, поэтому ядро сообщает о
//! прогрессе через колбэк. Один и тот же колбэк получают CLI и UI —
//! различается только отображение: CLI печатает строку прогресса в терминал,
//! UI рисует полосу и строку статуса.
//!
//! Колбэк вызывается из рабочих потоков слоёв OCR и ASR, поэтому он
//! защищён мьютексом (`ProgressSink`).

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::Stage;

/// Что произошло в пайплайне.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgressKind {
    /// Слой начался.
    Started,
    /// Сделано `done` из `total` единиц работы.
    Step,
    /// Слой завершён.
    Finished,
}

/// Событие прогресса: что делает слой и сколько работы сделано.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Событие: старт слоя, шаг или завершение.
    pub kind: ProgressKind,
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
            kind: ProgressKind::Started,
            stage,
            done: 0,
            total: 0,
            detail: detail.into(),
        }
    }

    /// Событие «слой завершён».
    pub fn finished(stage: Stage, detail: impl Into<String>) -> Self {
        Self {
            kind: ProgressKind::Finished,
            stage,
            done: 0,
            total: 0,
            detail: detail.into(),
        }
    }

    /// Событие «сделано `done` из `total`».
    pub fn step(stage: Stage, done: usize, total: usize, detail: impl Into<String>) -> Self {
        Self {
            kind: ProgressKind::Step,
            stage,
            done,
            total,
            detail: detail.into(),
        }
    }
}

/// Ход выполнения пайплайна в виде, пригодном для показа обоим интерфейсам.
///
/// CLI и UI получают это состояние из одного трекера ядра, поэтому проценты и
/// счётчики у них совпадают (REQ-00013).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressView {
    /// Событие: старт слоя, шаг или завершение.
    pub kind: ProgressKind,
    /// Слой пайплайна.
    pub stage: Stage,
    /// Имя слоя для машинного чтения: `scene`, `frame`, `asr`, `join`, `index`.
    pub slug: String,
    /// Название слоя по-русски.
    pub title: String,
    /// Номер слоя среди запрошенных, с нуля.
    pub stage_index: usize,
    /// Сколько слоёв запрошено.
    pub stage_count: usize,
    /// Выполнено единиц работы в текущем слое.
    pub done: usize,
    /// Всего единиц работы в текущем слое; 0 — неизвестно.
    pub total: usize,
    /// Общая доля выполненного по пайплайну, проценты: 0…100.
    pub percent: f32,
    /// Что происходит сейчас.
    pub detail: String,
}

/// Трекер хода выполнения: события ядра → состояние для интерфейсов.
///
/// Держит номер текущего слоя и его внутренний прогресс, из которых считается
/// общий процент пайплайна: завершённые слои дают полные доли, текущий — долю
/// по своему счётчику (если он известен).
#[derive(Debug, Clone)]
pub struct ProgressTracker {
    stages: Vec<Stage>,
    stage_index: usize,
    done: usize,
    total: usize,
    fraction: f64,
}

impl ProgressTracker {
    /// Трекер для набора запрошенных слоёв.
    pub fn new(stages: &[Stage]) -> Self {
        Self {
            stages: stages.to_vec(),
            stage_index: 0,
            done: 0,
            total: 0,
            fraction: 0.0,
        }
    }

    /// Принять событие ядра и вернуть состояние для показа.
    pub fn update(&mut self, event: &Progress) -> ProgressView {
        if let Some(index) = self.stages.iter().position(|s| *s == event.stage) {
            self.stage_index = index;
        }
        self.done = event.done;
        self.total = event.total;
        self.fraction = match event.kind {
            ProgressKind::Started => 0.0,
            ProgressKind::Finished => 1.0,
            ProgressKind::Step => {
                if event.total > 0 {
                    (event.done as f64 / event.total as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
        };
        self.view(event)
    }

    /// Текущее состояние без нового события.
    fn view(&self, event: &Progress) -> ProgressView {
        let count = self.stages.len().max(1) as f64;
        let percent = (((self.stage_index as f64 + self.fraction) / count) * 100.0).clamp(0.0, 100.0);
        ProgressView {
            kind: event.kind,
            stage: event.stage,
            slug: event.stage.slug().to_string(),
            title: event.stage.title().to_string(),
            stage_index: self.stage_index,
            stage_count: self.stages.len(),
            done: self.done,
            total: self.total,
            percent: percent as f32,
            detail: event.detail.clone(),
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
        assert_eq!(progress.kind, ProgressKind::Step);
    }

    #[test]
    fn started_and_finished_are_distinguishable() {
        assert_eq!(Progress::started(Stage::Asr, "x").kind, ProgressKind::Started);
        assert_eq!(Progress::finished(Stage::Asr, "x").kind, ProgressKind::Finished);
    }

    #[test]
    fn tracker_counts_percent_over_stages() {
        let stages = Stage::ALL.to_vec();
        let mut tracker = ProgressTracker::new(&stages);

        // Первый слой начался — процент ещё нулевой.
        let view = tracker.update(&Progress::started(Stage::SceneDetect, "детект сцен"));
        assert_eq!(view.stage_index, 0);
        assert_eq!(view.stage_count, 6);
        assert_eq!(view.percent, 0.0);

        // Первый слой завершён — шестая часть работы.
        let view = tracker.update(&Progress::finished(Stage::SceneDetect, "детект сцен"));
        assert!((view.percent - 16.67).abs() < 0.01, "процент: {}", view.percent);

        // Второй слой на середине — 16,7 % + половина его доли.
        let view = tracker.update(&Progress::step(Stage::FramesAndOcr, 5, 10, "OCR кадра"));
        assert!((view.percent - 25.0).abs() < 0.01, "процент: {}", view.percent);
        assert_eq!(view.done, 5);
        assert_eq!(view.total, 10);
    }

    #[test]
    fn tracker_handles_unknown_total() {
        let stages = vec![Stage::SceneDetect];
        let mut tracker = ProgressTracker::new(&stages);
        // Счётчик неизвестен — доля слоя нулевая, процент не уходит за 100.
        let view = tracker.update(&Progress::step(Stage::SceneDetect, 7, 0, "кадры"));
        assert_eq!(view.percent, 0.0);
        let view = tracker.update(&Progress::finished(Stage::SceneDetect, "готово"));
        assert!((view.percent - 100.0).abs() < 0.01, "процент: {}", view.percent);
    }

    #[test]
    fn view_carries_slug_and_title() {
        let stages = Stage::ALL.to_vec();
        let mut tracker = ProgressTracker::new(&stages);
        let view = tracker.update(&Progress::started(Stage::FramesAndOcr, "кадры"));
        assert_eq!(view.slug, "frame");
        assert_eq!(view.title, "кадры + OCR");
    }
}
