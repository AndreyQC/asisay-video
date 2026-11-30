//! Паритет результатов CLI и UI (REQ-00002).
//!
//! CLI и UI обязаны давать одинаковый результат для одного видеофайла при
//! одинаковых настройках пайплайна. Тест прогоняет ядро путём UI (с
//! колбэком прогресса) и путём CLI (без колбэка), затем сравнивает
//! артефакты посимвольно.
//!
//! Тест требует видеофайла: путь задаётся переменной окружения
//! `ASISAY_TEST_VIDEO`. Без неё тест пропускается — на машинах без
//! эталонной записи он не должен падать.

use std::path::{Path, PathBuf};

use asisay_video_core::pipeline::RunParams;
use asisay_video_core::progress::{self, Progress};
use asisay_video_core::Stage;

use asisay_video_ui::commands;

/// Путь к тестовому видео из окружения.
fn test_video() -> Option<PathBuf> {
    let value = std::env::var("ASISAY_TEST_VIDEO").ok()?;
    let path = PathBuf::from(value);
    path.is_file().then_some(path)
}

/// Хэш файла — для посимвольного сравнения.
fn file_hash(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    Some(format!("{hash:016x}"))
}

#[test]
fn ui_and_cli_produce_identical_artifacts() {
    let Some(video) = test_video() else {
        eprintln!("ASISAY_TEST_VIDEO не задан — тест паритета пропущен");
        return;
    };

    let root = std::env::temp_dir().join(format!("asisay-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let cli_dir = root.join("cli");
    let ui_dir = root.join("ui");
    std::fs::create_dir_all(&root).expect("временный каталог");

    let params = RunParams::default();

    // Путь CLI: ядро без колбэка прогресса.
    let cli = asisay_video_core::run_with_params(
        &video,
        &cli_dir,
        &Stage::ALL,
        &params,
        &asisay_video_core::scene::FfmpegTools::from_env(),
    )
    .expect("CLI-прогон выполнен");

    // Путь UI: тот же вызов ядра, но с колбэком прогресса.
    let events = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = events.clone();
    let sink = progress::sink(move |_event: Progress| {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let ui = commands::run_pipeline(&video, &ui_dir, &Stage::ALL, &params, Some(&sink))
        .expect("UI-прогон выполнен");

    assert_eq!(cli.scenes, ui.scenes, "число сцен различается");
    assert_eq!(cli.utterances, ui.utterances, "число реплик различается");
    let events = events.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        events > 0,
        "UI должен получать события прогресса, получено {events}"
    );

    // Посимвольное сравнение артефактов.
    for name in ["scenes.jsonl", "transcript.json", "representation.md"] {
        let cli_hash = file_hash(&cli_dir.join(name)).unwrap_or_else(|| panic!("нет {name} у CLI"));
        let ui_hash = file_hash(&ui_dir.join(name)).unwrap_or_else(|| panic!("нет {name} у UI"));
        assert_eq!(cli_hash, ui_hash, "файл {name} различается у CLI и UI");
    }

    let _ = std::fs::remove_dir_all(&root);
}
