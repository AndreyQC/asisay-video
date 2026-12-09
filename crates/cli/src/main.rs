//! CLI asisay-video: пайплайн компактного представления видеозаписи.
//!
//! Требования: REQ-00001 (headless-работа без интерактива, справка по
//! команде, ненулевой код возврата при ошибке, результат в файлах),
//! REQ-00002 (результат CLI и UI совпадает — CLI работает поверх того же
//! ядра), REQ-00013 (прогресс и строка статуса, без всплывающих окон
//! терминала).

use std::path::PathBuf;
use std::process::ExitCode;

use asisay_video_core::progress::{Progress, ProgressSink};
use asisay_video_core::{Stage, PIPELINE_VERSION};
use asisay_video_format::Roi;

mod progress;

const USAGE: &str = "\
asisay-video — компактное, поисковое представление видеозаписи

ИСПОЛЬЗОВАНИЕ:
    asisay-video <КОМАНДА> [АРГУМЕНТЫ]

КОМАНДЫ:
    run <VIDEO>            Обработать видеозапись: детект сцен, кадры + OCR,
                           ASR + диаризация, join, индекс, описания сцен.
                           Без интерактива.
    search <QUERY>         Полнотекстовый поиск по готовому представлению
                           (по OCR, описаниям и транскрипту), фильтр по
                           спикеру. Опции: --out <DIR>, --speaker <S1>.
    edit <SCENE>          Править сцену: границы по времени и кадр.
                           Опции: --out <DIR>, --start <ТАЙМКОД>,
                           --end <ТАЙМКОД>, --frame <ПУТЬ>.
    region-ocr            Распознать текст в выделенном фрагменте кадра:
                           локальный OCR кропа, при сомнении — модель.
                           Опции: --out <DIR>, --scene <N>, --roi <x,y,w,h>,
                           --config <ПУТЬ>, --rollback, --dry-run.
    desc                  Построить описания сцен по готовому каталогу
                           результата: видео заново не декодируется.
                           Опции: --out <DIR>, --config <ПУТЬ>,
                           --context <ПУТЬ>.
    frame-color           Цветной кадр сцены по требованию: кадр в
                           натуральном разрешении, без бинаризации, из
                           готового каталога результата.
                           Опции: --out <DIR>, --video <ПУТЬ>, --scene <N>,
                           --all, --format png|jpeg, --quality <1..100>.
    regress               Сравнить результат прогона с эталонным снапшотом:
                           расхождения перечисляются, регрессия — код 1.
                           Опции: --out <DIR>, --against <DIR>, --update.
    stages                 Список слоёв пайплайна и их требования.
    version                Версия пайплайна.
    help                   Эта справка.

ОПЦИИ run:
    --out <DIR>            Каталог результата (по умолчанию ./asisay-video-out).
    --stages <СПИСОК>     Слои пайплайна через запятую: scene, frame, asr,
                           join, index, desc (по умолчанию все).
    --asr-prompt <ТЕРМИНЫ> Термины домена для распознавания: XLSX|CSV|PicOS.
                           Нормализуют написание сокращений в тексте.
    --asr-model <ИМЯ>      Модель распознавания (по умолчанию large-v3-turbo).
    --asr-language <КОД>   Язык распознавания (по умолчанию ru; пусто — авто).
    --asr-models <DIR>     Каталог моделей ASR (по умолчанию models/asr).
    --asr-speaker-threshold <N>  Порог сходства голосов для диаризации,
                           0..1 (по умолчанию 0.45).
    --asr-speaker-window <С>  Окно эмбеддинга голоса, с (по умолчанию 2).
    --asr-speaker-hop <С>   Шаг окна эмбеддинга, с (по умолчанию 1).
    --dump-embeddings <ПУТЬ>  Выгрузить эмбеддинги окон речи в JSON — разбор
                           кластеризации офлайн, без повторного прогона ASR.
    --join-target-tokens <N>  Бюджет представления, токенов (по умолчанию 30000).
    --agent-config <ПУТЬ>  Конфигурация моделей агента (по умолчанию
                           asisay-video.yaml рядом с результатом или в
                           текущем каталоге).
    --agent-context <ПУТЬ> Файл контекста проекта: термины, участники, тема.
    --threads <N>          Потоков распознавания (по умолчанию — по ядрам).

ОПЦИИ desc:
    --out <DIR>            Каталог результата (по умолчанию ./asisay-video-out).
    --config <ПУТЬ>        Конфигурация моделей агента.
    --context <ПУТЬ>       Файл контекста проекта.

ОПЦИИ frame-color:
    --out <DIR>            Каталог результата (по умолчанию ./asisay-video-out).
    --video <ПУТЬ>         Видеозапись: кадр декодируется из неё по времени
                           сцены, пайплайн заново не прогоняется.
    --scene <N>            Номер сцены: цветной кадр одной сцены.
    --all                  Цветные кадры всех сцен (массовый прогон).
    --format <png|jpeg>    Формат файла (по умолчанию jpeg, качество 90).
    --quality <1..100>     Качество JPEG (по умолчанию 90).

ОПЦИИ region-ocr:
    --out <DIR>            Каталог результата (по умолчанию ./asisay-video-out).
    --scene <N>            Номер сцены.
    --roi <x,y,w,h>        Выделение на кадре сцены, пиксели файла кадра.
    --config <ПУТЬ>        Конфигурация моделей агента (порог сомнения —
                           agent.region.min_confidence).
    --dry-run              Только распознать, не записывая результат в сцену.
    --rollback             Убрать ручной результат: сцена возвращает
                           машинный текст.

ОПЦИИ regress:
    --out <DIR>            Каталог результата прогона для сравнения.
    --against <DIR>        Каталог эталонного снапшота.
    --update               Перезаписать эталон артефактами прогона из --out.

РЕЗУЛЬТАТ run:
    <DIR>/scenes.jsonl     Сцены: границы, кадр, OCR, описание, реплики.
    <DIR>/transcript.json  Реплики: время, спикер, текст.
    <DIR>/frames/*.png     Кадры-скриншоты сцен.
    <DIR>/frames_color/    Цветные кадры — по требованию, командой frame-color.
    <DIR>/index.db         Полнотекстовый индекс (SQLite FTS5).
    <DIR>/representation.md Компактное представление записи (сцена → реплики).
    <DIR>/meta.json        Версия пайплайна и параметры слоёв.

ПРИМЕРЫ:
    asisay-video run meeting.mp4 --out ./out
    asisay-video run meeting.mp4 --out ./out --stages scene
    asisay-video search \"XLSX\" --out ./out
    asisay-video edit 12 --out ./out --start 00:12:00.000 --end 00:12:30.000
    asisay-video region-ocr --scene 12 --roi 240,80,520,140 --out ./out
    asisay-video region-ocr --scene 12 --rollback --out ./out
    asisay-video desc --out ./out --config ./asisay-video.yaml
    asisay-video frame-color --scene 12 --video ./meeting.mp4 --out ./out
    asisay-video frame-color --scene 12 --video ./meeting.mp4 --out ./out --format png
";

/// Ошибка команды: код возврата и сообщение.
///
/// Код 2 — ошибка выполнения команды, код 1 — расхождение с эталоном
/// (регрессия): отчёт при этом печатается в stdout.
struct CliError {
    code: u8,
    message: String,
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self { code: 2, message }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("asisay-video: {}", err.message);
            ExitCode::from(err.code)
        }
    }
}

fn dispatch(args: &[String]) -> Result<(), CliError> {
    let Some(command) = args.first() else {
        eprint!("{USAGE}");
        return Err("не указана команда".to_string().into());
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
        "run" => cmd_run(&args[1..]).map_err(CliError::from),
        "search" => cmd_search(&args[1..]).map_err(CliError::from),
        "edit" => cmd_edit(&args[1..]).map_err(CliError::from),
        "region-ocr" => cmd_region_ocr(&args[1..]).map_err(CliError::from),
        "desc" => cmd_desc(&args[1..]).map_err(CliError::from),
        "frame-color" => cmd_frame_color(&args[1..]).map_err(CliError::from),
        "regress" => cmd_regress(&args[1..]),
        "rebuild" => cmd_rebuild(&args[1..]).map_err(CliError::from),
        other => Err(format!("неизвестная команда: {other} (см. help)").into()),
    }
}

/// `run <VIDEO> [--out DIR] [--stages LIST] [--asr-prompt TERMS] ...`
fn cmd_run(args: &[String]) -> Result<(), String> {
    let mut video: Option<PathBuf> = None;
    let mut out = PathBuf::from("asisay-video-out");
    let mut stages: Option<Vec<Stage>> = None;
    let mut params = asisay_video_core::pipeline::RunParams::default();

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
            "--stages" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--stages требует значения".to_string())?;
                stages = Some(parse_stages(value)?);
            }
            "--asr-prompt" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--asr-prompt требует значения".to_string())?;
                params.asr.initial_prompt = value.clone();
            }
            "--asr-model" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--asr-model требует значения".to_string())?;
                params.asr.model = value.clone();
            }
            "--asr-language" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--asr-language требует значения".to_string())?;
                params.asr.language = value.clone();
            }
            "--asr-models" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--asr-models требует значения".to_string())?;
                params.asr.models_dir = PathBuf::from(value);
            }
            "--asr-speaker-threshold" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--asr-speaker-threshold требует значения".to_string())?;
                let threshold: f32 = value
                    .parse()
                    .map_err(|_| format!("--asr-speaker-threshold: не число: {value}"))?;
                if !(0.0..=1.0).contains(&threshold) {
                    return Err("--asr-speaker-threshold: должно быть от 0 до 1".to_string());
                }
                params.asr.speaker_threshold = threshold;
            }
            "--asr-speaker-window" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--asr-speaker-window требует значения".to_string())?;
                let window: f32 = value
                    .parse()
                    .map_err(|_| format!("--asr-speaker-window: не число: {value}"))?;
                if window <= 0.0 {
                    return Err("--asr-speaker-window: должно быть больше 0".to_string());
                }
                params.asr.speaker_window_s = window;
            }
            "--asr-speaker-hop" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--asr-speaker-hop требует значения".to_string())?;
                let hop: f32 = value
                    .parse()
                    .map_err(|_| format!("--asr-speaker-hop: не число: {value}"))?;
                if hop <= 0.0 {
                    return Err("--asr-speaker-hop: должно быть больше 0".to_string());
                }
                params.asr.speaker_hop_s = hop;
            }
            "--dump-embeddings" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--dump-embeddings требует значения".to_string())?;
                params.asr.speaker_dump_embeddings = Some(PathBuf::from(value));
            }
            "--join-target-tokens" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--join-target-tokens требует значения".to_string())?;
                let tokens: usize = value
                    .parse()
                    .map_err(|_| format!("--join-target-tokens: не число: {value}"))?;
                if tokens < 100 {
                    return Err("--join-target-tokens: должно быть не меньше 100".to_string());
                }
                params.join.target_tokens = tokens;
            }
            "--threads" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--threads требует значения".to_string())?;
                let count: i32 = value
                    .parse()
                    .map_err(|_| format!("--threads: не число: {value}"))?;
                if count < 1 {
                    return Err("--threads: должно быть не меньше 1".to_string());
                }
                params.asr.num_threads = count;
            }
            "--agent-config" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--agent-config требует значения".to_string())?;
                params.agent.config_path = Some(PathBuf::from(value));
            }
            "--agent-context" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--agent-context требует значения".to_string())?;
                params.agent.context_path = Some(PathBuf::from(value));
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

    let stages = stages.unwrap_or_else(|| Stage::ALL.to_vec());

    // Прогресс и статус — в stderr, обновляются на месте; итог — в stdout
    // (REQ-00013). Ядро и CLI работают с одним трекером, поэтому числа
    // совпадают с UI. Принтер под мьютексом: колбэк зовут рабочие потоки
    // слоёв OCR и ASR.
    let printer = std::sync::Arc::new(std::sync::Mutex::new(progress::ProgressPrinter::new(
        &stages,
    )));
    let sink: ProgressSink = {
        let printer = printer.clone();
        asisay_video_core::progress::sink(move |event: Progress| {
            if let Ok(mut printer) = printer.lock() {
                printer.print(&event);
            }
        })
    };

    match asisay_video_core::pipeline::run_with_progress(
        &video,
        &out,
        &stages,
        &params,
        &asisay_video_core::scene::FfmpegTools::from_env(),
        Some(&sink),
    ) {
        Ok(summary) => {
            if let Ok(printer) = printer.lock() {
                printer.finish();
            }
            println!(
                "готово: {} сцен, {} реплик (pipeline {})",
                summary.scenes, summary.utterances, summary.pipeline_version
            );
            if summary.representation_tokens > 0 {
                println!(
                    "представление: ~{} токенов ({})",
                    summary.representation_tokens,
                    out.join("representation.md").display()
                );
            }
            println!("результат: {}", out.display());
            Ok(())
        }
        Err(err) => {
            // Строку прогресса надо закрыть, иначе сообщение об ошибке
            // приклеится к ней.
            if let Ok(printer) = printer.lock() {
                printer.finish();
            }
            Err(err.to_string())
        }
    }
}

/// Разобрать список слоёв: `scene,frame` → слои пайплайна.
fn parse_stages(value: &str) -> Result<Vec<Stage>, String> {
    let mut stages = Vec::new();
    for name in value.split(',') {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let stage = match name {
            "scene" => Stage::SceneDetect,
            "frame" => Stage::FramesAndOcr,
            "asr" => Stage::Asr,
            "join" => Stage::Join,
            "index" => Stage::Index,
            "desc" => Stage::Desc,
            other => return Err(format!("неизвестный слой: {other}")),
        };
        stages.push(stage);
    }
    if stages.is_empty() {
        return Err("--stages: пустой список".to_string());
    }
    Ok(stages)
}

/// `edit <SCENE> [--out DIR] [--start TC] [--end TC] [--frame PATH]`
///
/// Правка сцены — тот же слой сцен, что и в UI (REQ-00012): границы по
/// времени и кадр. После правки пересобираются индекс и представление —
/// видео заново не декодируется.
fn cmd_edit(args: &[String]) -> Result<(), String> {
    let mut scene: Option<u32> = None;
    let mut out = PathBuf::from("asisay-video-out");
    let mut t_start: Option<String> = None;
    let mut t_end: Option<String> = None;
    let mut frame: Option<String> = None;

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
            "--start" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--start требует значения".to_string())?;
                t_start = Some(value.clone());
            }
            "--end" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--end требует значения".to_string())?;
                t_end = Some(value.clone());
            }
            "--frame" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--frame требует значения".to_string())?;
                frame = Some(value.clone());
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}"));
            }
            other => {
                if scene.is_some() {
                    return Err(format!("лишний аргумент: {other}"));
                }
                scene = Some(
                    other
                        .parse()
                        .map_err(|_| format!("edit: номер сцены не число: {other}"))?,
                );
            }
        }
        i += 1;
    }

    let scene = scene.ok_or_else(|| "edit требует номер сцены".to_string())?;

    // Границы и кадр берутся из текущего слоя сцен, если не заданы явно.
    let scenes = asisay_video_core::pipeline::read_scenes(&out).map_err(|e| e.to_string())?;
    let current = scenes
        .iter()
        .find(|item| item.scene_id == scene)
        .ok_or_else(|| format!("сцена не найдена: {scene}"))?;
    let t_start = t_start.unwrap_or_else(|| current.t_start.clone());
    let t_end = t_end.unwrap_or_else(|| current.t_end.clone());
    let frame = frame.or_else(|| Some(current.frame.clone()));

    let edit = asisay_video_core::edit::SceneEdit {
        scene_id: scene,
        t_start,
        t_end,
        frame,
    };
    let outcome = asisay_video_core::edit::apply_edit(
        &out,
        &edit,
        &asisay_video_core::pipeline::RunParams::default(),
    )
    .map_err(|e| e.to_string())?;

    println!(
        "сцена {}: {} — {}, кадр {}",
        outcome.scene.scene_id,
        outcome.scene.t_start,
        outcome.scene.t_end,
        outcome.scene.frame
    );
    println!(
        "пересобрано: {} сцен, {} реплик, представление ~{} токенов",
        outcome.scenes, outcome.utterances, outcome.representation_tokens
    );
    Ok(())
}

/// `region-ocr --scene <N> --roi <x,y,w,h> [--out DIR] [--config PATH]`
///
/// Ручное распознавание текста в выделенном фрагменте кадра (REQ-00015).
/// Выделение задаётся координатами пикселей кадра сцены (`frames/sNNN.png`).
///
/// Сначала работает локальный OCR кропа; если уверенности не хватает (порог
/// — `agent.region.min_confidence`), зовётся корпоративная модель, которой
/// уходит кроп, а не кадр целиком. Результат записывается в сцену, а
/// представление и индекс пересобираются — видео заново не декодируется.
///
/// `--rollback` убирает ручной результат: сцена возвращает машинный текст.
fn cmd_region_ocr(args: &[String]) -> Result<(), String> {
    let mut out = PathBuf::from("asisay-video-out");
    let mut agent = asisay_video_core::agent::AgentParams::default();
    let mut scene: Option<u32> = None;
    let mut roi: Option<Roi> = None;
    let mut rollback = false;
    let mut dry_run = false;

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
            "--config" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--config требует значения".to_string())?;
                agent.config_path = Some(PathBuf::from(value));
            }
            "--scene" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--scene требует значения".to_string())?;
                scene = Some(
                    value
                        .parse()
                        .map_err(|_| format!("--scene: не число: {value}"))?,
                );
            }
            "--roi" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--roi требует значения".to_string())?;
                roi = Some(parse_roi(value)?);
            }
            "--rollback" => rollback = true,
            "--dry-run" => dry_run = true,
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}"));
            }
            other => {
                return Err(format!("лишний аргумент: {other}"));
            }
        }
        i += 1;
    }

    let scene = scene.ok_or_else(|| "region-ocr требует --scene".to_string())?;
    let params = asisay_video_core::pipeline::RunParams::default();

    if rollback {
        let outcome = asisay_video_core::region::rollback(&out, scene, &params)
            .map_err(|e| e.to_string())?;
        println!(
            "сцена {}: ручной результат убран, текст сцены — машинный",
            outcome.scene.scene_id
        );
        println!(
            "пересобрано: {} сцен, {} реплик, представление ~{} токенов",
            outcome.scenes, outcome.utterances, outcome.representation_tokens
        );
        return Ok(());
    }

    let roi = roi.ok_or_else(|| {
        "region-ocr требует --roi x,y,w,h (или --rollback для отката)".to_string()
    })?;

    let outcome = asisay_video_core::region::recognize_scene(&out, scene, &roi, &agent)
        .map_err(|e| e.to_string())?;

    println!("сцена {}: движок {}", scene, outcome.engine);
    match outcome.confidence {
        Some(confidence) => println!("уверенность: {confidence:.2}"),
        None => println!("уверенность: нет (результат модели)"),
    }
    println!("текст:\n{}", outcome.text);

    if dry_run {
        println!("--dry-run: результат не сохранён");
        return Ok(());
    }

    let applied =
        asisay_video_core::region::apply(&out, scene, &outcome, &params).map_err(|e| e.to_string())?;
    println!(
        "пересобрано: {} сцен, {} реплик, представление ~{} токенов",
        applied.scenes, applied.utterances, applied.representation_tokens
    );
    println!("результат: {}", out.display());
    Ok(())
}

/// Разобрать выделение: `x,y,w,h` — координаты пикселей кадра сцены.
fn parse_roi(value: &str) -> Result<Roi, String> {
    let parts: Vec<&str> = value.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(format!("--roi: ожидается x,y,w,h, получено: {value}"));
    }
    let mut numbers = [0.0f32; 4];
    for (index, part) in parts.iter().enumerate() {
        numbers[index] = part
            .parse::<f32>()
            .map_err(|_| format!("--roi: не число: {part}"))?;
    }
    let [x, y, width, height] = numbers;
    if width <= 0.0 || height <= 0.0 {
        return Err("--roi: ширина и высота должны быть больше 0".to_string());
    }
    Ok(Roi {
        x,
        y,
        width,
        height,
    })
}

/// `regress --out DIR --against DIR [--update]`
///
/// Сравнить результат прогона с эталонным снапшотом. Расхождения
/// перечисляются, а не «молча проходят»: тексты реплик и таймкоды
/// сравниваются строго, OCR — с допуском, распределение реплик по спикерам —
/// с допуском (эмбеддинги окон считает многопочный ONNX, и на пограничных
/// репликах прогоны расходятся).
///
/// Код возврата: 0 — расхождений нет, 1 — регрессия, 2 — ошибка.
fn cmd_regress(args: &[String]) -> Result<(), CliError> {
    let mut out: Option<PathBuf> = None;
    let mut against: Option<PathBuf> = None;
    let mut update = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--out требует значения".to_string())?;
                out = Some(PathBuf::from(value));
            }
            "--against" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--against требует значения".to_string())?;
                against = Some(PathBuf::from(value));
            }
            "--update" => {
                update = true;
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}").into());
            }
            other => {
                return Err(format!("лишний аргумент: {other}").into());
            }
        }
        i += 1;
    }

    let out = out.ok_or_else(|| "regress требует --out".to_string())?;
    let against = against.ok_or_else(|| "regress требует --against".to_string())?;

    if update {
        let written = asisay_video_core::regress::update_snapshot(&out, &against)?;
        println!("эталон обновлён: {}", against.display());
        for name in &written {
            println!("  {name}");
        }
        return Ok(());
    }

    let tolerance = asisay_video_core::regress::Tolerance::default();
    let report = asisay_video_core::regress::compare(&out, &against, &tolerance)?;
    println!("сравнение с эталоном: {}", against.display());
    print!("{}", report.render());
    if !report.is_ok() {
        return Err(CliError {
            code: 1,
            message: format!("регрессия: {} расхождений", report.regressions.len()),
        });
    }
    Ok(())
}

/// `desc [--out DIR] [--config PATH] [--context PATH]`
///
/// Слой описаний сцен (REQ-00014): читает готовый `scenes.jsonl` и кадры,
/// обращается к vision-модели и записывает описание в сцену. Видео заново не
/// декодируется — после описаний пересобираются представление и индекс.
fn cmd_desc(args: &[String]) -> Result<(), String> {
    let mut out = PathBuf::from("asisay-video-out");
    let mut agent = asisay_video_core::agent::AgentParams::default();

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
            "--config" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--config требует значения".to_string())?;
                agent.config_path = Some(PathBuf::from(value));
            }
            "--context" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--context требует значения".to_string())?;
                agent.context_path = Some(PathBuf::from(value));
            }
            "--only-missing" => {
                // Продолжение после сбоя: описать только сцены без описания.
                agent.only_missing = true;
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}"));
            }
            other => {
                return Err(format!("лишний аргумент: {other}"));
            }
        }
        i += 1;
    }

    // Прогресс слоя описаний — в stderr, итог — в stdout (REQ-00013):
    // прогон 121 сцены идёт десятки минут, без статуса он выглядит зависшим.
    let printer = std::sync::Arc::new(std::sync::Mutex::new(progress::ProgressPrinter::new(
        &[Stage::Desc],
    )));
    let sink: ProgressSink = {
        let printer = printer.clone();
        asisay_video_core::progress::sink(move |event: Progress| {
            if let Ok(mut printer) = printer.lock() {
                printer.print(&event);
            }
        })
    };

    let outcome = {
        asisay_video_core::progress::emit(&sink, Progress::started(Stage::Desc, Stage::Desc.title()));
        let outcome = asisay_video_core::agent::desc::run_desc(
            &out,
            &agent,
            &asisay_video_core::pipeline::RunParams::default().join,
            Some(&sink),
        );
        asisay_video_core::progress::emit(&sink, Progress::finished(Stage::Desc, Stage::Desc.title()));
        outcome
    };

    if let Ok(printer) = printer.lock() {
        printer.finish();
    }
    let stats = outcome.map_err(|e| e.to_string())?;

    if stats.skipped {
        println!("слой описаний пропущен: {}", stats.reason);
        return Ok(());
    }
    for failure in &stats.failures {
        println!("сцена {}: описание не получено: {}", failure.scene_id, failure.reason);
    }
    println!(
        "описано сцен: {} из {} (ошибок: {})",
        stats.described, stats.scenes, stats.failed
    );
    if let Some(model) = &stats.model {
        println!("модель описаний: {model}");
    }
    if stats.payload_bytes > 0 {
        println!("отправлено кадров: {} КБ", stats.payload_bytes / 1024);
    }
    println!("результат: {}", out.display());
    Ok(())
}

/// `frame-color --out DIR --video PATH [--scene N | --all] [--format png|jpeg]`
///
/// Цветной кадр сцены по требованию (REQ-00017): кадр декодируется из
/// видеозаписи по времени сцены — пайплайн заново не прогоняется. Формат
/// выбирает пользователь: PNG (чёткость) или JPEG q90 (экономия места), по
/// умолчанию JPEG q90. Ссылка на кадр пишется в сцену полем `frame_color`.
fn cmd_frame_color(args: &[String]) -> Result<(), String> {
    let mut out = PathBuf::from("asisay-video-out");
    let mut video: Option<PathBuf> = None;
    let mut scene: Option<u32> = None;
    let mut all = false;
    let mut params = asisay_video_core::frame::color::ColorParams::default();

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
            "--video" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--video требует значения".to_string())?;
                video = Some(PathBuf::from(value));
            }
            "--scene" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--scene требует значения".to_string())?;
                scene = Some(
                    value
                        .parse()
                        .map_err(|_| format!("--scene: не число: {value}"))?,
                );
            }
            "--all" => all = true,
            "--format" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--format требует значения".to_string())?;
                params.format = asisay_video_core::frame::color::ColorFormat::parse(value)
                    .ok_or_else(|| {
                        format!("--format: неизвестный формат: {value} (png | jpeg)")
                    })?;
            }
            "--quality" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--quality требует значения".to_string())?;
                let quality: u8 = value
                    .parse()
                    .map_err(|_| format!("--quality: не число: {value}"))?;
                if !(1..=100).contains(&quality) {
                    return Err("--quality: должно быть от 1 до 100".to_string());
                }
                params.jpeg_quality = quality;
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}"));
            }
            other => {
                return Err(format!("лишний аргумент: {other}"));
            }
        }
        i += 1;
    }

    let video = video.ok_or_else(|| "frame-color требует --video <ПУТЬ>".to_string())?;
    if !video.exists() {
        return Err(format!("файл не найден: {}", video.display()));
    }
    if all && scene.is_some() {
        return Err("--scene и --all вместе нельзя".to_string());
    }
    if !all && scene.is_none() {
        return Err("frame-color требует --scene <N> или --all".to_string());
    }

    let tools = asisay_video_core::scene::FfmpegTools::from_env();
    let ids: Vec<u32> = match scene {
        Some(id) => vec![id],
        None => Vec::new(),
    };
    let outcomes =
        asisay_video_core::frame::color::color_frames(&out, &video, &ids, &params, &tools)
            .map_err(|e| e.to_string())?;

    for outcome in &outcomes {
        println!(
            "сцена {}: цветной кадр {}",
            outcome.scene.scene_id, outcome.relative
        );
        if let Some(roi) = outcome.roi_color {
            println!(
                "  выделение в координатах цветного кадра: {:.0},{:.0},{:.0},{:.0}",
                roi.x, roi.y, roi.width, roi.height
            );
        }
    }
    println!("кадров: {}", outcomes.len());
    println!("результат: {}", out.display());
    Ok(())
}

/// `rebuild [--out DIR] [--join-target-tokens N]`
///
/// Пересобрать представление и индекс по готовому слою сцен: видео заново
/// не декодируется, модель не вызывается. Тот же механизм, что после правки
/// сцены (REQ-00012), — им пересобираются и производные слои.
fn cmd_rebuild(args: &[String]) -> Result<(), String> {
    let mut out = PathBuf::from("asisay-video-out");
    let mut params = asisay_video_core::pipeline::RunParams::default();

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
            "--join-target-tokens" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--join-target-tokens требует значения".to_string())?;
                let tokens: usize = value
                    .parse()
                    .map_err(|_| format!("--join-target-tokens: не число: {value}"))?;
                if tokens < 100 {
                    return Err("--join-target-tokens: должно быть не меньше 100".to_string());
                }
                params.join.target_tokens = tokens;
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестная опция: {other}"));
            }
            other => {
                return Err(format!("лишний аргумент: {other}"));
            }
        }
        i += 1;
    }

    let summary = asisay_video_core::pipeline::rebuild_derived(&out, &params)
        .map_err(|e| e.to_string())?;
    println!(
        "пересобрано: {} сцен, {} реплик, представление ~{} токенов",
        summary.scenes, summary.utterances, summary.representation_tokens
    );
    println!("результат: {}", out.display());
    Ok(())
}

/// `search <QUERY> [--out DIR] [--speaker S]`
fn cmd_search(args: &[String]) -> Result<(), String> {
    let mut query: Option<String> = None;
    let mut out = PathBuf::from("asisay-video-out");
    let mut speaker: Option<String> = None;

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
            "--speaker" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--speaker требует значения".to_string())?;
                speaker = Some(value.clone());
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

    match asisay_video_core::index::search_with_speaker(&query, speaker.as_deref(), &index) {
        Ok(hits) => {
            for hit in hits {
                let who = if hit.speaker.is_empty() {
                    "экран".to_string()
                } else {
                    hit.speaker.clone()
                };
                println!(
                    "{} {} {} [{}] — {}",
                    hit.scene_id, hit.t_start, hit.frame, who, hit.snippet
                );
            }
            Ok(())
        }
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roi_is_parsed_from_four_numbers() {
        let roi = parse_roi("240,80,520,140").expect("выделение разобрано");
        assert_eq!(roi.x, 240.0);
        assert_eq!(roi.y, 80.0);
        assert_eq!(roi.width, 520.0);
        assert_eq!(roi.height, 140.0);
    }

    #[test]
    fn roi_accepts_fractional_coordinates() {
        let roi = parse_roi(" 10.5 , 20.25 , 100 , 50 ").expect("выделение разобрано");
        assert_eq!(roi.x, 10.5);
        assert_eq!(roi.y, 20.25);
    }

    #[test]
    fn malformed_roi_is_rejected() {
        assert!(parse_roi("240,80,520").is_err(), "не хватает числа");
        assert!(parse_roi("240,80,520,140,7").is_err(), "лишнее число");
        assert!(parse_roi("a,b,c,d").is_err(), "не числа");
        assert!(parse_roi("240,80,0,140").is_err(), "нулевая ширина");
        assert!(parse_roi("240,80,520,-5").is_err(), "отрицательная высота");
    }
}
