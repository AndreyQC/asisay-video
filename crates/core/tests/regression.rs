//! Авто-регрессия пайплайна по эталонному отрезку.
//!
//! Снапшот `tests/etalon/seg5m` — результат прогона пятиминутного отрезка
//! эталонной записи (задача `20261129_668`). Отрезок — внешний файл: исходная
//! запись в git не лежит, как и сам отрезок. Поэтому сквозной тест выключен
//! по умолчанию и включается флагом:
//!
//! ```powershell
//! $env:ASISAY_ETALON_VIDEO = "C:\repos\personal\asisay-video\probe_out\etalon\seg5m.mp4"
//! cargo test --release -p asisay-video-core --test regression -- --ignored
//! ```
//!
//! Команда вырезки отрезка из исходной записи — в README репозитория.

use std::path::{Path, PathBuf};

use asisay_video_core::pipeline::RunParams;
use asisay_video_core::regress::{compare, Tolerance};
use asisay_video_core::{run_with_params, scene::FfmpegTools, Stage};

/// Термины домена — как в эталонном прогоне.
const PROMPT: &str = "XLSX|CSV|PicOS|SOS|ONLYOFFICE|LibreOffice|OCR|API|JSON|XML";

/// Корень репозитория: от каталога крейта `crates/core` на два уровня вверх.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .to_path_buf()
}

/// Каталог эталонного снапшота пятиминутного отрезка.
fn snapshot_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("etalon")
        .join("seg5m")
}

#[test]
fn etalon_snapshot_is_present_and_consistent() {
    let dir = snapshot_dir();
    for name in ["scenes.jsonl", "transcript.json", "meta.json"] {
        assert!(dir.join(name).exists(), "в снапшоте есть {name}");
    }

    let scenes = asisay_video_core::pipeline::read_scenes(&dir).expect("сцены читаются");
    let transcript =
        asisay_video_core::pipeline::read_transcript(&dir).expect("транскрипт читается");
    assert!(!scenes.is_empty(), "в снапшоте есть сцены");
    assert!(!transcript.utterances.is_empty(), "в снапшоте есть реплики");

    let mut previous: Option<u64> = None;
    for scene in &scenes {
        // Идентификатор сцены — её начало в миллисекундах (REQ-00020): он
        // не зависит от позиции в списке и не переиспользуется.
        assert_eq!(
            scene.scene_id as u64, scene.t_start_ms,
            "идентификатор сцены совпадает с её началом"
        );
        assert!(!scene.t_start.is_empty(), "у сцены есть начало");
        assert!(!scene.t_end.is_empty(), "у сцены есть конец");
        if let Some(previous) = previous {
            assert!(
                scene.t_start_ms > previous,
                "идентификаторы сцен не повторяются и идут по времени"
            );
        }
        previous = Some(scene.t_start_ms);
    }
    for utterance in &transcript.utterances {
        assert!(!utterance.speaker.is_empty(), "у реплики есть спикер");
        assert!(!utterance.text.is_empty(), "у реплики есть текст");
    }

    // Отрезок выбран так, чтобы на нём было несколько голосов: иначе
    // диаризация в эталоне не проверяется.
    let speakers: std::collections::BTreeSet<&str> = transcript
        .utterances
        .iter()
        .map(|u| u.speaker.as_str())
        .collect();
    assert!(
        speakers.len() >= 3,
        "в эталоне несколько голосов: {speakers:?}"
    );
}

#[test]
#[ignore = "нужен эталонный отрезок и модели"]
fn segment_run_matches_etalon_snapshot() {
    let video = PathBuf::from(
        std::env::var("ASISAY_ETALON_VIDEO")
            .expect("ASISAY_ETALON_VIDEO — путь к эталонному отрезку"),
    );
    assert!(video.exists(), "отрезок на месте: {}", video.display());

    let root = repo_root();
    std::env::set_var("ASISAY_ASR_MODELS", root.join("models/asr"));
    std::env::set_var("ASISAY_OCR_MODELS", root.join("models/ocr"));

    let out = std::env::temp_dir().join(format!("asisay-regress-run-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);

    let mut params = RunParams::default();
    params.asr.initial_prompt = PROMPT.to_string();
    params.asr.language = "ru".to_string();
    params.asr.speaker_threshold = 0.45;
    params.asr.num_threads = 8;

    let stages = [
        Stage::SceneDetect,
        Stage::FramesAndOcr,
        Stage::Asr,
        Stage::Join,
        Stage::Index,
    ];
    run_with_params(&video, &out, &stages, &params, &FfmpegTools::from_env())
        .expect("пайплайн отработал");

    let report = compare(&out, &snapshot_dir(), &Tolerance::default()).expect("сравнение выполнено");
    assert!(report.is_ok(), "регрессия: {:?}", report.regressions);
    println!("{}", report.render());

    let _ = std::fs::remove_dir_all(&out);
}
