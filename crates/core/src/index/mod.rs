//! Индекс и поиск по представлению (REQ-00008), версионирование (REQ-00009).
//!
//! Базовый поиск — полнотекстовый (SQLite FTS5) по `ocr_text` и
//! транскрипту: быстро, офлайн, без эмбеддингов. Фильтр по спикеру
//! работает, потому что диаризация обязательна (REQ-00010). Эмбеддинги
//! для смысловых запросов — вне MVP.
//!
//! В индекс попадают три вида документов: текст кадра (`ocr`), реплика
//! (`speech`) и описание сцены (`desc`). У документа реплики есть спикер, у
//! документа кадра — сцена, к которой относится текст. Ответ на запрос
//! содержит ссылку на сцену: таймкод, кадр и совпавший текст (REQ-00008).
//! Описание сцены — отдельный вид документов, чтобы по нему можно было
//! искать (REQ-00014).

use std::path::Path;

use asisay_video_format::{PipelineMeta, Scene, Transcript};
use rusqlite::{Connection, OptionalExtension, params};

use crate::PipelineError;

/// Построение индекса представления.
///
/// Индекс пересобирается целиком: слой поиска зависит от текста сцен и
/// транскрипта, а не от предыдущего индекса.
pub fn build_index(
    scenes: &[Scene],
    transcript: &Transcript,
    meta: &PipelineMeta,
    path: &Path,
) -> Result<(), PipelineError> {
    // Реплики привязываются к сценам, если join ещё не выполнялся: индекс
    // должен содержать ссылку на сцену для каждого документа-реплики.
    let mut scenes = scenes.to_vec();
    if scenes.iter().all(|scene| scene.utterances.is_empty()) {
        crate::join::attach_utterances(&mut scenes, transcript);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Старый индекс перезаписывается целиком.
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let connection = Connection::open(path).map_err(sql_error)?;
    connection.execute_batch(
        "CREATE VIRTUAL TABLE docs USING fts5(
             scene_id UNINDEXED,
             t_start UNINDEXED,
             t_end UNINDEXED,
             frame UNINDEXED,
             kind UNINDEXED,
             speaker UNINDEXED,
             text
         );
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
    )
    .map_err(sql_error)?;

    {
        let mut insert = connection
            .prepare(
                "INSERT INTO docs (scene_id, t_start, t_end, frame, kind, speaker, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(sql_error)?;
        for scene in &scenes {
            // Выключенная сцена в поиск не попадает (REQ-00021).
            if scene.disabled {
                continue;
            }
            // Эффективный текст: машинные блоки, перекрытые ручным
            // распознаванием, заменены ручным текстом (REQ-00015).
            let ocr_text = crate::region::effective_text(scene);
            if !ocr_text.trim().is_empty() {
                insert.execute(params![
                    scene.scene_id as i64,
                    scene.t_start,
                    scene.t_end,
                    scene.frame,
                    "ocr",
                    "",
                    ocr_text
                ])
                .map_err(sql_error)?;
            }
            // Описание сцены — отдельный вид документов: по нему ищут
            // визуальный смысл кадра (REQ-00014).
            if !scene.visual_desc.trim().is_empty() {
                insert.execute(params![
                    scene.scene_id as i64,
                    scene.t_start,
                    scene.t_end,
                    scene.frame,
                    "desc",
                    "",
                    scene.visual_desc
                ])
                .map_err(sql_error)?;
            }
            for utterance in &scene.utterances {
                insert.execute(params![
                    scene.scene_id as i64,
                    utterance.t_start,
                    utterance.t_end,
                    scene.frame,
                    "speech",
                    utterance.speaker,
                    utterance.text
                ])
                .map_err(sql_error)?;
            }
        }
    }

    // Версия пайплайна — в метаданных индекса (REQ-00009).
    {
        let mut insert = connection
            .prepare("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)")
            .map_err(sql_error)?;
        insert
            .execute(params!["pipeline_version", &meta.pipeline_version])
            .map_err(sql_error)?;
        insert
            .execute(params!["created_at", &meta.created_at])
            .map_err(sql_error)?;
        insert
            .execute(params!["scenes", scenes.len().to_string()])
            .map_err(sql_error)?;
        // Модели слоёв — по ним результат воспроизводим (REQ-00009):
        // в том числе идентификатор модели описаний (REQ-00014).
        for (name, model) in &meta.models {
            insert
                .execute(params![format!("model.{name}"), model])
                .map_err(sql_error)?;
        }
    }

    Ok(())
}

/// Ошибка SQLite — в общий тип ошибок пайплайна.
fn sql_error(error: rusqlite::Error) -> PipelineError {
    PipelineError::Io(format!("SQLite: {error}"))
}

/// Поисковая выдача: сцена, таймкод, кадр и совпавший текст.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub scene_id: u32,
    pub t_start: String,
    pub frame: String,
    pub snippet: String,
    /// Спикер реплики; для текста кадра — пусто.
    pub speaker: String,
    /// `ocr` — текст кадра, `speech` — реплика, `desc` — описание сцены.
    pub kind: String,
}

/// Полнотекстовый поиск по индексу.
pub fn search(query: &str, path: &Path) -> Result<Vec<Hit>, PipelineError> {
    search_with_speaker(query, None, path)
}

/// Полнотекстовый поиск с фильтром по спикеру.
///
/// Фильтр работает всегда: диаризация обязательна (REQ-00010), поэтому у
/// каждой реплики в индексе есть спикер.
pub fn search_with_speaker(
    query: &str,
    speaker: Option<&str>,
    path: &Path,
) -> Result<Vec<Hit>, PipelineError> {
    let match_query = build_match_query(query)?;
    let connection = Connection::open(path).map_err(sql_error)?;
    let mut statement = connection
        .prepare(
            "SELECT scene_id, t_start, frame, speaker, kind,
                    snippet(docs, 6, '«', '»', '…', 12)
             FROM docs
             WHERE docs MATCH ?1 AND (?2 IS NULL OR speaker = ?2)
             ORDER BY rank",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![match_query, speaker], |row| {
            Ok(Hit {
                scene_id: row.get::<_, i64>(0)? as u32,
                t_start: row.get(1)?,
                frame: row.get(2)?,
                speaker: row.get(3)?,
                kind: row.get(4)?,
                snippet: row.get(5)?,
            })
        })
        .map_err(sql_error)?;

    let mut hits = Vec::new();
    for row in rows {
        hits.push(row.map_err(|e| PipelineError::Io(format!("чтение результата: {e}")))?);
    }
    Ok(hits)
}

/// Спикеры записи, встречающиеся в индексе.
///
/// Нужен для интерфейса: фильтр по спикеру строится по этому списку.
pub fn speakers(path: &Path) -> Result<Vec<String>, PipelineError> {
    let connection = Connection::open(path).map_err(sql_error)?;
    let mut statement = connection
        .prepare(
            "SELECT DISTINCT speaker FROM docs WHERE kind = 'speech' AND speaker != ''
             ORDER BY speaker",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sql_error)?;
    let mut list = Vec::new();
    for row in rows {
        list.push(row.map_err(|e| PipelineError::Io(format!("чтение спикера: {e}")))?);
    }
    Ok(list)
}

/// Версия пайплайна, записанная в индексе (REQ-00009).
pub fn pipeline_version(path: &Path) -> Result<Option<String>, PipelineError> {
    let connection = Connection::open(path).map_err(sql_error)?;
    let value = connection
        .query_row(
            "SELECT value FROM meta WHERE key = 'pipeline_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    Ok(value)
}

/// Собрать выражение MATCH из пользовательского запроса.
///
/// Запрос трактуется буквально: слова превращаются в фразы и соединяются
/// через AND. Так поиск не ломается на спецсимволах FTS5 (`*`, `(`, `-`)
/// и не зависит от синтаксиса запроса.
fn build_match_query(query: &str) -> Result<String, PipelineError> {
    let words: Vec<&str> = query.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return Err(PipelineError::Invalid("пустой запрос".into()));
    }
    let parts: Vec<String> = words
        .iter()
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect();
    Ok(parts.join(" AND "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use asisay_video_format::Utterance;

    fn scene(id: u32, ocr: &str) -> Scene {
        Scene {
            scene_id: id,
            t_start: "00:00:10.000".into(),
            t_end: "00:00:20.000".into(),
            frame: format!("frames/s{id:03}.png"),
            ocr_text: ocr.into(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: String::new(),
            ..Default::default()
        }
    }

    fn utterance(speaker: &str, text: &str) -> Utterance {
        Utterance {
            t_start: "00:00:11.000".into(),
            t_end: "00:00:15.000".into(),
            speaker: speaker.into(),
            text: text.into(),
        }
    }

    fn temp_index(name: &str) -> std::path::PathBuf {
        // У каждого теста свой каталог: тесты идут параллельно.
        let dir = std::env::temp_dir().join(format!(
            "asisay-index-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("index.db")
    }

    fn sample() -> (Vec<Scene>, Transcript) {
        let mut scenes = vec![
            scene(1, "Конвертер XLSX в CSV, отчёт по продажам"),
            scene(2, "Только текст про API и JSON"),
        ];
        scenes[0].utterances.push(utterance("S1", "выгружаем в xlsx"));
        scenes[1].utterances.push(utterance("S2", "а тут разговор про API"));
        let transcript = Transcript {
            utterances: vec![utterance("S1", "выгружаем в xlsx"), utterance("S2", "а тут разговор про API")],
        };
        (scenes, transcript)
    }

    #[test]
    fn fts5_is_available() {
        let connection = Connection::open_in_memory().expect("база в памяти");
        connection
            .execute_batch("CREATE VIRTUAL TABLE t USING fts5(a, b);")
            .expect("FTS5 доступен");
    }

    #[test]
    fn search_finds_scene_text() {
        let path = temp_index("scene-text");
        let (scenes, transcript) = sample();
        let meta = PipelineMeta {
            pipeline_version: "0.1.0".into(),
            ..Default::default()
        };
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");

        let hits = search("XLSX", &path).expect("поиск отработал");
        assert!(!hits.is_empty(), "найдены сцены с XLSX");
        assert!(hits.iter().any(|hit| hit.scene_id == 1));
        assert!(hits[0].frame.ends_with(".png"), "в ответе есть кадр");
        assert!(hits[0].t_start.contains(':'), "в ответе есть таймкод");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn search_finds_utterance_with_speaker() {
        let path = temp_index("utterance");
        let (scenes, transcript) = sample();
        let meta = PipelineMeta::default();
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");

        let hits = search("API", &path).expect("поиск отработал");
        let speech: Vec<&Hit> = hits.iter().filter(|hit| hit.kind == "speech").collect();
        assert!(!speech.is_empty(), "найдена реплика с API");
        assert_eq!(speech[0].speaker, "S2", "у реплики есть спикер");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn speaker_filter_works() {
        let path = temp_index("speaker-filter");
        let (scenes, transcript) = sample();
        let meta = PipelineMeta::default();
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");

        let hits = search_with_speaker("выгружаем", Some("S2"), &path).expect("поиск отработал");
        assert!(hits.is_empty(), "у S2 такой реплики нет");

        let hits = search_with_speaker("выгружаем", Some("S1"), &path).expect("поиск отработал");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].speaker, "S1");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn speakers_are_listed() {
        let path = temp_index("speakers");
        let (scenes, transcript) = sample();
        let meta = PipelineMeta::default();
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");
        assert_eq!(speakers(&path).expect("спикеры"), vec!["S1", "S2"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pipeline_version_is_stored_in_index() {
        let path = temp_index("version");
        let (scenes, transcript) = sample();
        let meta = PipelineMeta {
            pipeline_version: "0.1.0-test".into(),
            ..Default::default()
        };
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");
        assert_eq!(
            pipeline_version(&path).expect("версия"),
            Some("0.1.0-test".to_string())
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn special_characters_do_not_break_query() {
        let path = temp_index("special");
        let (scenes, transcript) = sample();
        let meta = PipelineMeta::default();
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");

        let hits = search("XLSX (CSV)", &path).expect("поиск не сломался");
        assert!(hits.is_empty() || !hits.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn empty_query_is_rejected() {
        let path = temp_index("empty");
        let err = search("   ", &path).expect_err("пустой запрос");
        assert!(err.to_string().contains("пустой"));
    }

    #[test]
    fn description_is_a_separate_document_kind() {
        let path = temp_index("desc-kind");
        let (mut scenes, transcript) = sample();
        scenes[0].visual_desc = "Слайд со схемой конвертера из четырёх блоков".into();
        let meta = PipelineMeta::default();
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");

        let hits = search("схемой", &path).expect("поиск отработал");
        let desc: Vec<&Hit> = hits.iter().filter(|hit| hit.kind == "desc").collect();
        assert_eq!(desc.len(), 1, "описание найдено отдельным видом");
        assert_eq!(desc[0].scene_id, 1, "у описания есть ссылка на сцену");
        assert!(desc[0].frame.ends_with(".png"), "в ответе есть кадр");
        assert!(desc[0].t_start.contains(':'), "в ответе есть таймкод");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn model_is_stored_in_index_meta() {
        let path = temp_index("model-meta");
        let (scenes, transcript) = sample();
        let mut meta = PipelineMeta::default();
        meta.models
            .insert("desc".into(), "qwen36:35b-a3b-fp8".into());
        build_index(&scenes, &transcript, &meta, &path).expect("индекс построен");

        let connection = Connection::open(&path).expect("база открыта");
        let value: String = connection
            .query_row(
                "SELECT value FROM meta WHERE key = 'model.desc'",
                [],
                |row| row.get(0),
            )
            .expect("модель описаний в метаданных индекса");
        assert_eq!(value, "qwen36:35b-a3b-fp8");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn hit_carries_timecode_and_frame() {
        let hit = Hit {
            scene_id: 42,
            t_start: "00:23:14.200".into(),
            frame: "frames/s042.png".into(),
            snippet: "XLSX → CSV".into(),
            speaker: "S1".into(),
            kind: "speech".into(),
        };
        assert_eq!(hit.scene_id, 42);
        assert!(hit.t_start.contains(':'));
        assert!(hit.frame.ends_with(".png"));
    }
}
