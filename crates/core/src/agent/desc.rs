//! Слой описаний сцен — REQ-00014.
//!
//! Слой пересобираемый и производный: он читает готовый `scenes.jsonl` и
//! кадры, обращается к vision-модели и записывает описание в запись сцены.
//! Декод видео, детект сцен и OCR не повторяются (REQ-00009) — счётчики этих
//! слоёв не растут.
//!
//! Ошибка модели не роняет прогон: описание остаётся пустым, причина
//! попадает в лог и в отчёт слоя, остальные артефакты и код возврата не
//! меняются. Без конфигурации моделей слой просто пропускается: артефакты
//! отличаются только пустым `visual_desc`.
//!
//! Фокус описания — кадр своей сцены. Если у сцены задан выделенный
//! фрагмент (REQ-00015, задача 640), описание строится по кропу этого
//! фрагмента: одно выделение — общий фокус для текста и для описания.
//! Без выделения в модель уходит кадр целиком.

use std::path::{Path, PathBuf};

use asisay_video_format::{Scene, Transcript};

use crate::join::JoinParams;
use crate::progress::{emit, Progress, ProgressSink};
use crate::Stage;

use super::client::{ChatClient, ImagePayload, ResolvedModel, encode_frame_jpeg, encode_image_jpeg};
use super::config::{AgentConfig, AgentParams};
use super::context::ProjectContext;
use super::prompt::{ScenePrompt, parse_description, system_prompt_with_context, user_message};

/// Итог слоя описаний.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DescStats {
    /// Сцен в прогоне.
    pub scenes: usize,
    /// Сцен с заполненным описанием.
    pub described: usize,
    /// Сцен, где описание получить не удалось.
    pub failed: usize,
    /// Слой пропущен (нет конфигурации или она неверна).
    pub skipped: bool,
    /// Почему слой пропущен или сработал частично.
    pub reason: String,
    /// Причины по отдельным сценам.
    pub failures: Vec<SceneFailure>,
    /// Суммарный размер отправленных кадров, байт.
    pub payload_bytes: usize,
    /// Модель, которой построены описания (идентификатор у провайдера).
    pub model: Option<String>,
}

/// Неудача по отдельной сцене.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneFailure {
    pub scene_id: u32,
    pub reason: String,
}

/// Прогнать слой описаний по готовому каталогу результата.
///
/// Не падает из-за недоступности модели: ошибки сцен собираются в отчёт.
pub fn run_desc(
    out: &Path,
    agent: &AgentParams,
    join: &JoinParams,
    sink: Option<&ProgressSink>,
) -> Result<DescStats, crate::PipelineError> {
    let mut scenes = crate::pipeline::read_scenes(out)?;
    if scenes.is_empty() {
        return Err(crate::PipelineError::Invalid(
            "нет сцен для описаний: сначала выполни слои детекта и кадров".into(),
        ));
    }

    let stats = match prepare(out, agent) {
        Ok(prepared) => describe_all(out, &prepared, &mut scenes, sink)?,
        Err(reason) => DescStats {
            scenes: scenes.len(),
            skipped: true,
            reason,
            ..Default::default()
        },
    };

    // Сцены с описаниями записываются на диск, производные слои
    // (представление и индекс) пересобираются — без повторного дека,
    // детекта и OCR.
    write_and_rebuild(out, &scenes, join, &stats)?;
    Ok(stats)
}

/// Подготовка: конфигурация, модель, клиент, контекст, промпты.
struct Prepared {
    client: ChatClient,
    system_prompt: String,
    user_template: String,
    max_width: u32,
    quality: u8,
    window_s: u32,
    only_missing: bool,
}

/// Собрать всё нужное для запросов; ошибка — с понятной причиной.
fn prepare(out: &Path, agent: &AgentParams) -> Result<Prepared, String> {
    let Some(config_path) = super::config::find_config(agent.config_path.as_deref(), Some(out))
    else {
        return Err(format!(
            "конфигурация моделей не найдена ({}): слой описаний пропущен",
            super::config::CONFIG_FILE_NAME
        ));
    };
    let config = AgentConfig::load(&config_path).map_err(|e| e.to_string())?;
    let (model_id, model_config) = config.desc_model().map_err(|e| e.to_string())?;
    let resolved = ResolvedModel::resolve(model_id, model_config, config.agent.allow_external)
        .map_err(|e| e.to_string())?;
    let client = ChatClient::new(resolved).map_err(|e| e.to_string())?;

    let base_dir = config_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    // Контекст проекта: явный путь важнее пути из конфигурации.
    let context_path = agent
        .context_path
        .clone()
        .or_else(|| config.agent.context.path.clone())
        .map(|path| resolve_path(&base_dir, path));
    let context = match &context_path {
        Some(path) if path.exists() => ProjectContext::load(path).map_err(|e| e.to_string())?,
        _ => ProjectContext::default(),
    };

    let system_prompt = system_prompt_with_context(
        config
            .agent
            .context
            .system_prompt_path
            .as_ref()
            .map(|path| resolve_path(&base_dir, path.clone()))
            .as_deref(),
        &context,
    )
    .map_err(|e| e.to_string())?;
    let user_template = super::prompt::user_template(
        config
            .agent
            .context
            .user_template_path
            .as_ref()
            .map(|path| resolve_path(&base_dir, path.clone()))
            .as_deref(),
    )
    .map_err(|e| e.to_string())?;

    Ok(Prepared {
        client,
        system_prompt,
        user_template,
        max_width: config.agent.desc.frame_max_width,
        quality: config.agent.desc.frame_jpeg_quality,
        window_s: config.agent.context.utterance_window_s,
        only_missing: agent.only_missing,
    })
}

/// Путь относительно каталога конфигурации, если он не абсолютный.
fn resolve_path(base: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// Описать все сцены; ошибка отдельной сцены не мешает остальным.
fn describe_all(
    out: &Path,
    prepared: &Prepared,
    scenes: &mut [Scene],
    sink: Option<&ProgressSink>,
) -> Result<DescStats, crate::PipelineError> {
    let transcript = crate::pipeline::read_transcript(out)?;
    let total = scenes.len();
    let mut stats = DescStats {
        scenes: total,
        model: Some(prepared.client.model().model.clone()),
        ..Default::default()
    };

    for (index, scene) in scenes.iter_mut().enumerate() {
        // Выключенная сцена описания не запрашивает (REQ-00021).
        if scene.disabled {
            continue;
        }
        // Продолжение после сбоя: уже описанные сцены не трогаются.
        if prepared.only_missing && !scene.visual_desc.trim().is_empty() {
            continue;
        }
        let frame_path = out.join(&scene.frame);
        let scene_prompt = ScenePrompt {
            scene_id: scene.scene_id,
            time_range: format!("{} — {}", scene.t_start, scene.t_end),
            // Эффективный текст: с ручным результатом перекрытые машинные
            // блоки уже заменены (REQ-00015).
            ocr_text: crate::region::effective_text(scene),
            utterances: utterances_window(&transcript, scene, prepared.window_s),
        };
        let user = user_message(&prepared.user_template, &scene_prompt);

        match describe_scene(prepared, &frame_path, &user, scene.roi) {
            Ok((description, bytes)) => {
                scene.visual_desc = description;
                stats.described += 1;
                stats.payload_bytes += bytes;
            }
            Err(reason) => {
                stats.failed += 1;
                stats.failures.push(SceneFailure {
                    scene_id: scene.scene_id,
                    reason,
                });
            }
        }

        if let Some(sink) = sink {
            emit(
                sink,
                Progress::step(Stage::Desc, index + 1, total, "описание сцены"),
            );
        }
    }

    // Описано считаются все сцены с непустым описанием — в том числе
    // оставленные с прошлого прогона (`--only-missing`).
    stats.described = scenes
        .iter()
        .filter(|scene| !scene.visual_desc.trim().is_empty())
        .count();
    if stats.failed > 0 {
        stats.reason = format!(
            "{} из {} сцен не описаны: причины в отчёте слоя",
            stats.failed, total
        );
    }
    Ok(stats)
}

/// Описать одну сцену: кадр → модель → описание.
///
/// Фокус — выделенный фрагмент кадра, если он задан (REQ-00015): в модель
/// уходит кроп области, а не весь кадр.
fn describe_scene(
    prepared: &Prepared,
    frame_path: &Path,
    user: &str,
    roi: Option<asisay_video_format::Roi>,
) -> Result<(String, usize), String> {
    if !frame_path.exists() {
        return Err(format!("кадр не найден: {}", frame_path.display()));
    }
    let image: ImagePayload = match roi {
        Some(roi) => {
            let crop = crate::region::crop(frame_path, &roi).map_err(|e| e.to_string())?;
            encode_image_jpeg(&crop, prepared.max_width, prepared.quality)
                .map_err(|e| e.to_string())?
        }
        None => encode_frame_jpeg(frame_path, prepared.max_width, prepared.quality)
            .map_err(|e| e.to_string())?,
    };
    let bytes = image.bytes;

    let outcome = prepared
        .client
        .chat(&prepared.system_prompt, user, Some(&image))
        .map_err(|e| e.to_string())?;
    let description = parse_description(&outcome.content).map_err(|e| e.to_string())?;
    Ok((description, bytes))
}

/// Реплики вокруг сцены — окно в секундах от её начала.
fn utterances_window(transcript: &Transcript, scene: &Scene, window_s: u32) -> String {
    let start = asisay_video_format::parse_timecode(&scene.t_start).unwrap_or(0.0);
    let window = window_s as f64;

    let mut lines: Vec<String> = Vec::new();
    for utterance in &transcript.utterances {
        let utterance_start = asisay_video_format::parse_timecode(&utterance.t_start).unwrap_or(0.0);
        let utterance_end = asisay_video_format::parse_timecode(&utterance.t_end).unwrap_or(utterance_start);
        // Реплика попадает в окно, если пересекает его.
        if utterance_end < start - window || utterance_start > start + window {
            continue;
        }
        lines.push(format!(
            "[{} {}] {}",
            utterance.speaker, utterance.t_start, utterance.text
        ));
    }

    if lines.is_empty() {
        // Транскрипта нет или он пуст — берём реплики самой сцены.
        for utterance in &scene.utterances {
            lines.push(format!(
                "[{} {}] {}",
                utterance.speaker, utterance.t_start, utterance.text
            ));
        }
    }
    lines.join("\n")
}

/// Записать сцены и пересобрать производные слои.
fn write_and_rebuild(
    out: &Path,
    scenes: &[Scene],
    join: &JoinParams,
    stats: &DescStats,
) -> Result<(), crate::PipelineError> {
    crate::pipeline::write_scenes(out, scenes)?;

    let representation = crate::join::build_representation(scenes, join);
    crate::pipeline::write_representation(out, &representation)?;

    let transcript = crate::pipeline::read_transcript(out)?;
    let mut meta = crate::pipeline::read_meta(out);
    if !meta.pipeline_version.is_empty() {
        meta.params
            .insert("desc.scenes".into(), stats.scenes.to_string());
        meta.params
            .insert("desc.described".into(), stats.described.to_string());
        meta.params.insert("desc.failed".into(), stats.failed.to_string());
        if let Some(model) = &stats.model {
            // Идентификатор модели описаний — в метаданные (REQ-00009).
            meta.models.insert("desc".into(), model.clone());
        }
        if let Some(failure) = stats.failures.first() {
            meta.params.insert(
                "desc.last_failure".into(),
                format!("{}: {}", failure.scene_id, failure.reason),
            );
        }
    }
    // Объём представления — после сборки: по нему видно, что урезалось.
    meta.params.insert(
        "join.representation_tokens".into(),
        representation.tokens.to_string(),
    );
    crate::pipeline::write_meta(out, &meta)?;

    let index_path = out.join("index.db");
    crate::index::build_index(scenes, &transcript, &meta, &index_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_keeps_utterances_around_scene() {
        let transcript = Transcript {
            utterances: vec![
                asisay_video_format::Utterance {
                    t_start: "00:00:00.000".into(),
                    t_end: "00:00:05.000".into(),
                    speaker: "S1".into(),
                    text: "далеко".into(),
                },
                asisay_video_format::Utterance {
                    t_start: "00:10:00.000".into(),
                    t_end: "00:10:04.000".into(),
                    speaker: "S2".into(),
                    text: "рядом".into(),
                },
            ],
        };
        let scene = Scene {
            scene_id: 1,
            t_start: "00:10:00.000".into(),
            t_end: "00:10:10.000".into(),
            frame: "frames/s001.png".into(),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: String::new(),
            ..Default::default()
        };
        let window = utterances_window(&transcript, &scene, 60);
        assert!(window.contains("рядом"));
        assert!(!window.contains("далеко"));
    }

    #[test]
    fn missing_config_skips_layer() {
        let dir = std::env::temp_dir().join(format!("asisay-desc-skip-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let scenes = vec![Scene {
            scene_id: 1,
            t_start: "00:00:00.000".into(),
            t_end: "00:00:10.000".into(),
            frame: "frames/s001.png".into(),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: String::new(),
            ..Default::default()
        }];
        crate::pipeline::write_scenes(&dir, &scenes).expect("сцены записаны");

        let agent = AgentParams {
            config_path: Some(dir.join("нет-такого.yaml")),
            context_path: None,
            only_missing: false,
        };
        let stats = run_desc(&dir, &agent, &JoinParams::default(), None).expect("слой отработал");
        assert!(stats.skipped, "слой пропущен: {stats:?}");
        assert!(
            stats.reason.contains("нет-такого.yaml"),
            "в причине назван файл конфигурации: {}",
            stats.reason
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
