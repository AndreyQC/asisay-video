//! CLI asisay-video: пайплайн компактного представления видеозаписи.
//!
//! Требования: REQ-00001 (headless-работа без интерактива, справка по
//! команде, ненулевой код возврата при ошибке, результат в файлах),
//! REQ-00002 (результат CLI и UI совпадает — CLI работает поверх того же
//! ядра).

use std::path::PathBuf;
use std::process::ExitCode;

use asisay_video_core::{Stage, PIPELINE_VERSION};

const USAGE: &str = "\
asisay-video — компактное, поисковое представление видеозаписи

ИСПОЛЬЗОВАНИЕ:
    asisay-video <КОМАНДА> [АРГУМЕНТЫ]

КОМАНДЫ:
    run <VIDEO>            Обработать видеозапись: детект сцен, кадры + OCR,
                           ASR + диаризация, join, индекс. Без интерактива.
    search <QUERY>         Полнотекстовый поиск по готовому представлению
                           (по OCR и транскрипту), фильтр по спикеру.
    stages                 Список слоёв пайплайна и их требования.
    version                Версия пайплайна.
    help                   Эта справка.

ОПЦИИ run:
    --out <DIR>            Каталог результата (по умолчанию ./asisay-video-out).

РЕЗУЛЬТАТ run:
    <DIR>/scenes.jsonl     Сцены: границы, кадр, OCR, описание, реплики.
    <DIR>/transcript.json  Реплики: время, спикер, текст.
    <DIR>/frames/*.png     Кадры-скриншоты сцен.
    <DIR>/index.db         Полнотекстовый индекс (SQLite FTS5).

ПРИМЕРЫ:
    asisay-video run meeting.mp4 --out ./out
    asisay-video search \"XLSX\" --out ./out
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("asisay-video: {err}");
            ExitCode::from(2)
        }
    }
}

fn dispatch(args: &[String]) -> Result<(), String> {
    let Some(command) = args.first() else {
        eprint!("{USAGE}");
        return Err("не указана команда".to_string());
    };

    match command.as_str() {
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        "version" | "--version" | "-V" => {
            println!("asisay-video {PIPELINE_VERSION}");
            Ok(())
        }
        "stages" => {
            for (i, stage) in Stage::ALL.iter().enumerate() {
                println!("{}. {}", i + 1, stage.title());
            }
            Ok(())
        }
        "run" => cmd_run(&args[1..]),
        "search" => cmd_search(&args[1..]),
        other => Err(format!("неизвестная команда: {other} (см. help)")),
    }
}

/// `run <VIDEO> [--out DIR]`
fn cmd_run(args: &[String]) -> Result<(), String> {
    let mut video: Option<PathBuf> = None;
    let mut out = PathBuf::from("asisay-video-out");

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--out требует значения".to_string())?;
                out = PathBuf::from(value);
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}"));
            }
            other => {
                if video.is_some() {
                    return Err(format!("лишний аргумент: {other}"));
                }
                video = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }

    let video = video.ok_or_else(|| "run требует путь к видео".to_string())?;
    if !video.exists() {
        return Err(format!("файл не найден: {}", video.display()));
    }

    match asisay_video_core::run(&video, &Stage::ALL) {
        Ok(summary) => {
            println!(
                "готово: {} сцен, {} реплик (pipeline {})",
                summary.scenes, summary.utterances, summary.pipeline_version
            );
            println!("результат: {}", out.display());
            Ok(())
        }
        Err(err) => Err(err.to_string()),
    }
}

/// `search <QUERY> [--out DIR]`
fn cmd_search(args: &[String]) -> Result<(), String> {
    let mut query: Option<String> = None;
    let mut out = PathBuf::from("asisay-video-out");

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--out требует значения".to_string())?;
                out = PathBuf::from(value);
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}"));
            }
            other => {
                if query.is_some() {
                    return Err(format!("лишний аргумент: {other}"));
                }
                query = Some(other.to_string());
            }
        }
        i += 1;
    }

    let query = query.ok_or_else(|| "search требует запрос".to_string())?;
    let index = out.join("index.db");
    if !index.exists() {
        return Err(format!("индекс не найден: {}", index.display()));
    }

    match asisay_video_core::index::search(&query, &index) {
        Ok(hits) => {
            for hit in hits {
                println!(
                    "{} {} {} — {}",
                    hit.scene_id, hit.t_start, hit.frame, hit.snippet
                );
            }
            Ok(())
        }
        Err(err) => Err(err.to_string()),
    }
}
