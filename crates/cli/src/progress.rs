//! Вывод прогресса и статуса в терминал (REQ-00013).
//!
//! CLI получает события прогресса из ядра и печатает их одной строкой в
//! stderr: полоса прогресса, процент, текущий этап и что происходит сейчас.
//! Строка обновляется на месте (каретка возвращается в начало), поэтому в
//! терминале видно один актуальный статус, а не журнал.
//!
//! Итоговая сводка печатается в stdout — вывод пайплайна остаётся пригодным
//! для перенаправления.

use std::io::Write;

use asisay_video_core::progress::{Progress, ProgressTracker, ProgressView};
use asisay_video_core::Stage;

/// Ширина полосы прогресса, символов.
const BAR_WIDTH: usize = 24;

/// Принтер прогресса: держит трекер ядра и рисует строку статуса.
pub struct ProgressPrinter {
    tracker: ProgressTracker,
    /// Длина последней напечатанной строки — чтобы затереть хвост.
    painted: usize,
}

impl ProgressPrinter {
    /// Принтер для набора запрошенных слоёв.
    pub fn new(stages: &[Stage]) -> Self {
        Self {
            tracker: ProgressTracker::new(stages),
            painted: 0,
        }
    }

    /// Напечатать состояние прогона.
    pub fn print(&mut self, event: &Progress) {
        let view = self.tracker.update(event);
        let line = render(&view);
        let mut stderr = std::io::stderr();
        // Хвост затираем пробелами: строка могла стать короче предыдущей.
        let padding = " ".repeat(self.painted.saturating_sub(line.chars().count()));
        let _ = write!(stderr, "\r{line}{padding}");
        let _ = stderr.flush();
        self.painted = line.chars().count();
    }

    /// Завершить строку прогресса — перевод строки после последнего события.
    pub fn finish(&self) {
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr);
        let _ = stderr.flush();
    }
}

/// Строка статуса: полоса, процент, этап и текущее действие.
fn render(view: &ProgressView) -> String {
    let filled = ((view.percent / 100.0) * BAR_WIDTH as f32).round() as usize;
    let filled = filled.min(BAR_WIDTH);
    let bar = format!("{}{}", "█".repeat(filled), "░".repeat(BAR_WIDTH - filled));

    let counter = match (view.total, view.kind) {
        (total, _) if total > 0 => format!(" {}/{}", view.done, view.total),
        _ => String::new(),
    };
    let stage = format!("{}/{} {}", view.stage_index + 1, view.stage_count, view.title);
    format!(
        "[{bar}] {:>3}% {stage} — {}{counter}",
        view.percent.round() as i32,
        view.detail
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Строка по событию — без записи в stderr.
    fn line_for(event: &Progress) -> String {
        let mut tracker = ProgressTracker::new(&Stage::ALL.to_vec());
        let view = tracker.update(event);
        render(&view)
    }

    #[test]
    fn line_shows_bar_percent_and_stage() {
        let line = line_for(&Progress::started(Stage::SceneDetect, "детект сцен"));
        assert!(line.contains('░'), "полоса нарисована: {line}");
        assert!(line.contains('%'), "процент показан: {line}");
        assert!(line.contains("детект сцен"), "этап назван: {line}");
        assert!(line.contains("1/5"), "номер этапа показан: {line}");
    }

    #[test]
    fn line_carries_counter_when_known() {
        let line = line_for(&Progress::step(Stage::FramesAndOcr, 5, 10, "OCR кадра"));
        assert!(line.contains("5/10"), "счётчик показан: {line}");
    }

    #[test]
    fn line_has_no_counter_when_unknown() {
        let line = line_for(&Progress::started(Stage::Join, "join"));
        assert!(!line.contains("/0"), "счётчика нет: {line}");
    }

    #[test]
    fn finished_stage_fills_the_bar() {
        let line = line_for(&Progress::finished(Stage::SceneDetect, "детект сцен"));
        assert!(line.contains("20%"), "процент этапа: {line}");
    }

    #[test]
    fn bar_grows_with_percent() {
        let before = line_for(&Progress::started(Stage::Asr, "декод"));
        let after = line_for(&Progress::step(Stage::Asr, 10, 10, "распознавание"));
        assert!(
            after.matches('█').count() > before.matches('█').count(),
            "полоса выросла: {before} → {after}"
        );
    }
}
