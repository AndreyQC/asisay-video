//! Сравнение результата прогона с эталонным снапшотом.
//!
//! Эталон — набор артефактов (`scenes.jsonl`, `transcript.json`, `meta.json`)
//! прогона известного отрезка записи. Сравнение отвечает на вопрос «сломала
//! правка движка вывод?», не превращая шум исходника в ложные срабатывания.
//!
//! Политика допусков (решение владельца, 03.12):
//!
//! - тексты реплик сравниваются **строго** — ASR воспроизводим;
//! - OCR сравнивается **с допуском**: доля сцен, где текст отличается
//!   заметнее 20 % символов, не должна превышать 10 % сцен;
//! - распределение реплик по спикерам — **с допуском**: доля главного
//!   спикера ±2 п. п., число спикеров ±1. Эмбеддинги окон считает
//!   многопочный ONNX, и в последних разрядах прогоны расходятся: на
//!   пограничной реплике этого хватает для смены спикера.
//!
//! Эталон лежит рядом с тестами (репозиторий кода), а не в мастере: снапшот
//! — фикстура движка, и версионируется вместе с ним.

use std::path::Path;

use asisay_video_format::{parse_timecode, Scene, Utterance};
// `Transcript` нужен только тестам (make_transcript) — в обычной сборке импорт
// был бы неиспользуемым и давал предупреждение.
#[cfg(test)]
use asisay_video_format::Transcript;

use crate::pipeline;

/// Допуски сравнения с эталоном.
#[derive(Debug, Clone)]
pub struct Tolerance {
    /// Допуск числа сцен: `max(scene_count_abs, доля от числа сцен)`.
    pub scene_count_abs: usize,
    /// Доля числа сцен, допустимая как расхождение.
    pub scene_count_rel: f64,
    /// Допуск расхождения границ сцен и таймкодов реплик, с.
    pub time_s: f64,
    /// Доля сцен с заметным отличием OCR-текста, выше которой — регрессия.
    pub ocr_scene_ratio: f64,
    /// Доля отличающихся символов внутри OCR-текста сцены, выше которой
    /// отличие считается заметным.
    pub ocr_char_ratio: f64,
    /// Сколько расхождений в текстах реплик допустимо (0 — строго).
    pub text_mismatch_allowed: usize,
    /// Допуск числа спикеров.
    pub speaker_delta: i64,
    /// Допуск доли главного спикера, п. п.
    pub main_share_pp: f64,
}

impl Default for Tolerance {
    fn default() -> Self {
        Self {
            scene_count_abs: 1,
            scene_count_rel: 0.02,
            time_s: 0.5,
            ocr_scene_ratio: 0.10,
            ocr_char_ratio: 0.20,
            text_mismatch_allowed: 0,
            speaker_delta: 1,
            main_share_pp: 2.0,
        }
    }
}

/// Отчёт о сравнении: что сломано, что в допуске, и сводные числа.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Расхождения, которые считаются регрессией.
    pub regressions: Vec<String>,
    /// Расхождения в пределах допуска — для сведения.
    pub notes: Vec<String>,
    /// Сводные числа прогона и эталона.
    pub stats: Vec<(String, String)>,
}

impl Report {
    /// Регрессий нет — результат совпадает с эталоном в пределах допусков.
    pub fn is_ok(&self) -> bool {
        self.regressions.is_empty()
    }

    /// Текстовый отчёт для CLI.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (name, value) in &self.stats {
            out.push_str(&format!("  {name}: {value}\n"));
        }
        if !self.notes.is_empty() {
            out.push_str("  в допуске:\n");
            for note in &self.notes {
                out.push_str(&format!("    · {note}\n"));
            }
        }
        if self.regressions.is_empty() {
            out.push_str("ИТОГ: совпадает с эталоном в пределах допусков\n");
        } else {
            out.push_str("ИТОГ: РЕГРЕССИЯ\n");
            for regression in &self.regressions {
                out.push_str(&format!("  ✗ {regression}\n"));
            }
        }
        out
    }
}

/// Параметры прогона, которые зависят от результата, а не от настроек:
/// их значения меняются от прогона к прогону, поэтому не сверяются.
const DERIVED_PARAMS: &[&str] = &[
    "join.attached",
    "join.orphan_utterances",
    "join.representation_tokens",
    "join.silent_scenes",
    "join.spanning_utterances",
    "join.utterances",
];

/// Сравнить каталог результата с эталонным снапшотом.
pub fn compare(actual: &Path, snapshot: &Path, tol: &Tolerance) -> Result<Report, String> {
    let actual_scenes = read_scenes_or_empty(actual)?;
    let expected_scenes = read_scenes_or_empty(snapshot)?;
    let actual_transcript = pipeline::read_transcript(actual).map_err(|e| e.to_string())?;
    let expected_transcript = pipeline::read_transcript(snapshot).map_err(|e| e.to_string())?;
    let actual_meta = pipeline::read_meta(actual);
    let expected_meta = pipeline::read_meta(snapshot);

    let mut report = Report::default();

    compare_params(&actual_meta.params, &expected_meta.params, &mut report);
    compare_scenes(&actual_scenes, &expected_scenes, tol, &mut report);
    compare_transcript(
        &actual_transcript.utterances,
        &expected_transcript.utterances,
        tol,
        &mut report,
    );

    Ok(report)
}

/// Перезаписать эталонный снапшот артефактами текущего прогона.
///
/// Копируются только сравниваемые артефакты: `scenes.jsonl`,
/// `transcript.json`, `meta.json`. Кадры и индекс в снапшот не попадают —
/// они не сравниваются и весят много.
pub fn update_snapshot(actual: &Path, snapshot: &Path) -> Result<Vec<String>, String> {
    let mut written = Vec::new();
    std::fs::create_dir_all(snapshot).map_err(|e| format!("снапшот не создан: {e}"))?;
    for name in ["scenes.jsonl", "transcript.json", "meta.json"] {
        let from = actual.join(name);
        if !from.exists() {
            return Err(format!("в каталоге прогона нет {name}"));
        }
        let to = snapshot.join(name);
        std::fs::copy(&from, &to).map_err(|e| format!("{name} не скопирован: {e}"))?;
        written.push(name.to_string());
    }
    Ok(written)
}

/// Прочитать сцены; отсутствующий `scenes.jsonl` — пустой список, а не
/// ошибка: снапшот может сниматься со слоя ASR без сцен.
fn read_scenes_or_empty(dir: &Path) -> Result<Vec<Scene>, String> {
    if !dir.join("scenes.jsonl").exists() {
        return Ok(Vec::new());
    }
    pipeline::read_scenes(dir).map_err(|e| e.to_string())
}

/// Сверить параметры прогона: сравнение с эталоном бессмысленно, если
/// прогоны сделаны на разных настройках.
fn compare_params(
    actual: &std::collections::BTreeMap<String, String>,
    expected: &std::collections::BTreeMap<String, String>,
    report: &mut Report,
) {
    for (key, want) in expected {
        if DERIVED_PARAMS.contains(&key.as_str()) {
            continue;
        }
        match actual.get(key) {
            Some(got) if got == want => {}
            Some(got) => report.regressions.push(format!(
                "параметр {key}: в эталоне «{want}», в прогоне «{got}»"
            )),
            None => report
                .regressions
                .push(format!("параметр {key}: в эталоне «{want}», в прогоне нет")),
        }
    }
}

/// Сверить сцены: число, границы, OCR-текст и распределение реплик.
fn compare_scenes(
    actual: &[Scene],
    expected: &[Scene],
    tol: &Tolerance,
    report: &mut Report,
) {
    let allowed = tol.scene_count_abs.max(
        (expected.len() as f64 * tol.scene_count_rel).ceil() as usize,
    ) as i64;
    let delta = (actual.len() as i64 - expected.len() as i64).abs();
    report.stats.push((
        "сцены".to_string(),
        format!("{} (эталон {}, допуск ±{allowed})", actual.len(), expected.len()),
    ));
    if delta > allowed {
        report.regressions.push(format!(
            "число сцен изменилось: {} против {} — за пределами допуска",
            actual.len(),
            expected.len()
        ));
    }

    let common = actual.len().min(expected.len());
    let mut bound_diffs = Vec::new();
    for i in 0..common {
        let start_delta = time_delta(&actual[i].t_start, &expected[i].t_start);
        let end_delta = time_delta(&actual[i].t_end, &expected[i].t_end);
        if start_delta > tol.time_s || end_delta > tol.time_s {
            bound_diffs.push(format!(
                "сцена {}: начало {:+.2} с, конец {:+.2} с",
                actual[i].scene_id, start_delta, end_delta
            ));
        }
    }
    if !bound_diffs.is_empty() {
        report.regressions.push(format!(
            "границы сцен разошлись ({} сцен): {}",
            bound_diffs.len(),
            bound_diffs
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }

    // OCR: сцена считается отличающейся, если тексты расходятся сильнее
    // допуска по символам. Одна пустая и одна непустая строки — отличие.
    let mut ocr_diff = 0usize;
    for i in 0..common {
        let got = normalize_ocr(&actual[i].ocr_text);
        let want = normalize_ocr(&expected[i].ocr_text);
        if got == want {
            continue;
        }
        let similarity = text_similarity(&got, &want);
        if similarity < 1.0 - tol.ocr_char_ratio {
            ocr_diff += 1;
        }
    }
    let ocr_ratio = if common == 0 {
        0.0
    } else {
        ocr_diff as f64 / common as f64
    };
    report.stats.push((
        "OCR".to_string(),
        format!(
            "отличается {ocr_diff} из {common} сцен ({:.1} %, допуск {:.0} %)",
            ocr_ratio * 100.0,
            tol.ocr_scene_ratio * 100.0
        ),
    ));
    if ocr_ratio > tol.ocr_scene_ratio {
        report.regressions.push(format!(
            "OCR разошёлся: {ocr_diff} из {common} сцен ({:.1} %) — за пределами допуска {:.0} %",
            ocr_ratio * 100.0,
            tol.ocr_scene_ratio * 100.0
        ));
    } else if ocr_diff > 0 {
        report.notes.push(format!(
            "OCR: {ocr_diff} сцен отличаются в пределах допуска ({:.1} %)",
            ocr_ratio * 100.0
        ));
    }

    // Join: сколько реплик привязано к каждой сцене. Сдвиг границы на
    // полсекунды переносит одну реплику — это допустимо.
    let mut join_diffs = Vec::new();
    for i in 0..common {
        let got = actual[i].utterances.len() as i64;
        let want = expected[i].utterances.len() as i64;
        if (got - want).abs() > 1 {
            join_diffs.push(format!("сцена {}: {got} против {want}", actual[i].scene_id));
        }
    }
    if !join_diffs.is_empty() {
        report.regressions.push(format!(
            "распределение реплик по сценам изменилось ({} сцен): {}",
            join_diffs.len(),
            join_diffs
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
}

/// Сверить транскрипт: число реплик, тексты, таймкоды и спикеры.
fn compare_transcript(
    actual: &[Utterance],
    expected: &[Utterance],
    tol: &Tolerance,
    report: &mut Report,
) {
    report.stats.push((
        "реплики".to_string(),
        format!("{} (эталон {})", actual.len(), expected.len()),
    ));
    if actual.len() != expected.len() {
        report.regressions.push(format!(
            "число реплик изменилось: {} против {}",
            actual.len(),
            expected.len()
        ));
        return;
    }

    let mut text_diffs = Vec::new();
    let mut time_diffs = Vec::new();
    let mut speaker_changes = 0usize;
    for (i, (got, want)) in actual.iter().zip(expected.iter()).enumerate() {
        if got.text.trim() != want.text.trim() {
            text_diffs.push(format!(
                "реплика {}: «{}» вместо «{}»",
                i + 1,
                clip(&got.text, 60),
                clip(&want.text, 60)
            ));
        }
        let start_delta = time_delta(&got.t_start, &want.t_start);
        let end_delta = time_delta(&got.t_end, &want.t_end);
        if start_delta > tol.time_s || end_delta > tol.time_s {
            time_diffs.push(format!(
                "реплика {}: начало {:+.2} с, конец {:+.2} с",
                i + 1,
                start_delta,
                end_delta
            ));
        }
        if got.speaker != want.speaker {
            speaker_changes += 1;
        }
    }

    if text_diffs.len() > tol.text_mismatch_allowed {
        report.regressions.push(format!(
            "тексты реплик разошлись ({} из {}): {}",
            text_diffs.len(),
            actual.len(),
            text_diffs
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    if !time_diffs.is_empty() {
        report.regressions.push(format!(
            "таймкоды реплик разошлись ({}): {}",
            time_diffs.len(),
            time_diffs
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }

    // Спикеры: метки сравниваются с допуском — на пограничных репликах
    // эмбеддинги расходятся между прогонами.
    let got_dist = speaker_distribution(actual);
    let want_dist = speaker_distribution(expected);
    let got_share = main_share(&got_dist, actual.len());
    let want_share = main_share(&want_dist, expected.len());
    let speaker_delta = (got_dist.len() as i64 - want_dist.len() as i64).abs();
    report.stats.push((
        "спикеры".to_string(),
        format!(
            "{} (эталон {}, допуск ±{})",
            got_dist.len(),
            want_dist.len(),
            tol.speaker_delta
        ),
    ));
    report.stats.push((
        "главный спикер".to_string(),
        format!(
            "{:.1} % (эталон {:.1} %, допуск ±{:.0} п. п.)",
            got_share,
            want_share,
            tol.main_share_pp
        ),
    ));
    if speaker_delta > tol.speaker_delta {
        report.regressions.push(format!(
            "число спикеров изменилось: {} против {}",
            got_dist.len(),
            want_dist.len()
        ));
    }
    if (got_share - want_share).abs() > tol.main_share_pp {
        report.regressions.push(format!(
            "доля главного спикера изменилась: {:.1} % против {:.1} %",
            got_share, want_share
        ));
    }
    if speaker_changes > 0 {
        report.notes.push(format!(
            "сменился спикер у {speaker_changes} реплик из {} ({:.1} %) — в допуске",
            actual.len(),
            speaker_changes as f64 * 100.0 / actual.len().max(1) as f64
        ));
    }
    let got_sizes: Vec<usize> = got_dist.iter().map(|(_, n)| *n).collect();
    let want_sizes: Vec<usize> = want_dist.iter().map(|(_, n)| *n).collect();
    if got_sizes != want_sizes {
        report.notes.push(format!(
            "размеры кластеров: {} против {}",
            got_sizes
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("/"),
            want_sizes
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("/")
        ));
    }
}

/// Распределение реплик по спикерам: от большего к меньшему.
fn speaker_distribution(utterances: &[Utterance]) -> Vec<(String, usize)> {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for utterance in utterances {
        *counts.entry(utterance.speaker.clone()).or_insert(0) += 1;
    }
    let mut dist: Vec<(String, usize)> = counts.into_iter().collect();
    dist.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    dist
}

/// Доля реплик главного спикера, %.
fn main_share(dist: &[(String, usize)], total: usize) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let top = dist.first().map(|(_, n)| *n).unwrap_or(0);
    top as f64 * 100.0 / total as f64
}

/// Расхождение таймкодов в секундах (знак — сторона прогона).
fn time_delta(actual: &str, expected: &str) -> f64 {
    let a = parse_timecode(actual).unwrap_or(0.0);
    let b = parse_timecode(expected).unwrap_or(0.0);
    a - b
}

/// Нормализовать OCR-текст: регистр и пунктуация не считаются различием,
/// пробелы схлопываются.
fn normalize_ocr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            space = false;
        } else if !space {
            out.push(' ');
            space = true;
        }
    }
    out.trim().to_string()
}

/// Сходство двух строк: 1 — совпадают, 0 — не совпадают совсем.
fn text_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let max_len = a.chars().count().max(b.chars().count());
    if max_len == 0 {
        return 1.0;
    }
    1.0 - levenshtein(a, b) as f64 / max_len as f64
}

/// Расстояние Левенштейна между двумя строками.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Обрезать текст для отчёта.
fn clip(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(limit).collect();
    format!("{head}…")
}

/// Сцена и транскрипт для тестов — собираются вручную, без прогона
/// пайплайна.
#[cfg(test)]
pub(crate) fn make_scene(id: u32, start: &str, end: &str, ocr: &str, utt: usize) -> Scene {
    Scene {
        scene_id: id,
        t_start: start.to_string(),
        t_end: end.to_string(),
        frame: format!("frames/s{id:03}.png"),
        ocr_text: ocr.to_string(),
        visual_desc: String::new(),
        utterances: vec![make_utterance(start, "S1", "речь"); utt],
        motion: "static".to_string(),
        hash: "0000000000000000".to_string(),
        ..Default::default()
    }
}

/// Реплика для тестов.
#[cfg(test)]
pub(crate) fn make_utterance(start: &str, speaker: &str, text: &str) -> Utterance {
    Utterance {
        t_start: start.to_string(),
        t_end: start.to_string(),
        speaker: speaker.to_string(),
        text: text.to_string(),
    }
}

/// Транскрипт для тестов.
#[cfg(test)]
pub(crate) fn make_transcript(utterances: Vec<Utterance>) -> Transcript {
    Transcript { utterances }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ocr_drops_case_and_punctuation() {
        assert_eq!(
            normalize_ocr("  XLSX,   CSV!  "),
            "xlsx csv",
            "регистр и пунктуация не считаются различием"
        );
        assert_eq!(normalize_ocr(""), "");
    }

    #[test]
    fn levenshtein_counts_edits() {
        assert_eq!(levenshtein("", ""), 0);
        assert_eq!(levenshtein("abc", "abc"), 0);
        assert_eq!(levenshtein("abc", "abd"), 1);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
    }

    #[test]
    fn similarity_is_one_for_equal_texts() {
        assert_eq!(text_similarity("xlsx csv", "xlsx csv"), 1.0);
        assert!(text_similarity("xlsx csv", "xlsx json") < 1.0);
    }

    #[test]
    fn main_share_is_percentage_of_largest_cluster() {
        let dist = vec![
            ("S1".to_string(), 6),
            ("S2".to_string(), 2),
            ("S3".to_string(), 2),
        ];
        assert!((main_share(&dist, 10) - 60.0).abs() < 1e-9);
    }

    #[test]
    fn speaker_distribution_is_sorted_by_size() {
        let utterances = vec![
            make_utterance("00:00:01.000", "S2", "раз"),
            make_utterance("00:00:02.000", "S1", "два"),
            make_utterance("00:00:03.000", "S2", "два"),
        ];
        let dist = speaker_distribution(&utterances);
        assert_eq!(dist[0].0, "S2");
        assert_eq!(dist[0].1, 2);
        assert_eq!(dist[1].1, 1);
    }

    #[test]
    fn compare_reports_no_regression_for_equal_artifacts() {
        let dir = std::env::temp_dir().join(format!("asisay-regress-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("каталог создан");
        let scenes = vec![make_scene(1, "00:00:00.000", "00:01:00.000", "xlsx csv", 2)];
        let transcript = make_transcript(vec![
            make_utterance("00:00:01.000", "S1", "привет"),
            make_utterance("00:00:20.000", "S1", "пока"),
        ]);
        pipeline::write_scenes(&dir, &scenes).expect("сцены записаны");
        pipeline::write_transcript(&dir, &transcript).expect("транскрипт записан");
        pipeline::write_meta(&dir, &pipeline::read_meta(&dir)).expect("мета записана");

        let report = compare(&dir, &dir, &Tolerance::default()).expect("сравнение выполнено");
        assert!(report.is_ok(), "расхождений нет: {:?}", report.regressions);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compare_catches_changed_utterance_text() {
        let dir = std::env::temp_dir().join(format!("asisay-regress-text-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("каталог создан");
        let scenes = vec![make_scene(1, "00:00:00.000", "00:01:00.000", "xlsx csv", 1)];
        pipeline::write_scenes(&dir, &scenes).expect("сцены записаны");
        pipeline::write_transcript(
            &dir,
            &make_transcript(vec![make_utterance("00:00:01.000", "S1", "привет")]),
        )
        .expect("транскрипт записан");

        let other = dir.with_extension("other");
        let _ = std::fs::remove_dir_all(&other);
        std::fs::create_dir_all(&other).expect("каталог создан");
        pipeline::write_scenes(&other, &scenes).expect("сцены записаны");
        pipeline::write_transcript(
            &other,
            &make_transcript(vec![make_utterance("00:00:01.000", "S1", "здравствуйте")]),
        )
        .expect("транскрипт записан");

        let report = compare(&other, &dir, &Tolerance::default()).expect("сравнение выполнено");
        assert!(!report.is_ok(), "изменённый текст — регрессия");
        assert!(
            report.regressions.iter().any(|r| r.contains("тексты реплик")),
            "регрессия про текст: {:?}",
            report.regressions
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn compare_catches_collapsed_speakers() {
        let dir = std::env::temp_dir().join(format!("asisay-regress-collapse-{}", std::process::id()));
        let other = dir.with_extension("other");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
        std::fs::create_dir_all(&dir).expect("каталог создан");
        std::fs::create_dir_all(&other).expect("каталог создан");

        // Эталон: два голоса, главный занимает 10 реплик из 11.
        let mut expected = Vec::new();
        for _ in 0..10 {
            expected.push(make_utterance("00:00:01.000", "S1", "речь"));
        }
        expected.push(make_utterance("00:00:02.000", "S2", "речь"));
        pipeline::write_transcript(&dir, &make_transcript(expected)).expect("транскрипт записан");

        // Прогон: все реплики схлопнулись в один голос.
        let mut actual = Vec::new();
        for _ in 0..11 {
            actual.push(make_utterance("00:00:01.000", "S1", "речь"));
        }
        pipeline::write_transcript(&other, &make_transcript(actual)).expect("транскрипт записан");

        let report = compare(&other, &dir, &Tolerance::default()).expect("сравнение выполнено");
        assert!(!report.is_ok(), "схлопывание голосов — регрессия");
        assert!(
            report
                .regressions
                .iter()
                .any(|r| r.contains("главного спикера")),
            "регрессия про долю главного спикера: {:?}",
            report.regressions
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn compare_tolerates_borderline_speaker_change() {
        let dir = std::env::temp_dir().join(format!("asisay-regress-border-{}", std::process::id()));
        let other = dir.with_extension("other");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
        std::fs::create_dir_all(&dir).expect("каталог создан");
        std::fs::create_dir_all(&other).expect("каталог создан");

        let mut expected = Vec::new();
        for _ in 0..10 {
            expected.push(make_utterance("00:00:01.000", "S1", "речь"));
        }
        expected.push(make_utterance("00:00:02.000", "S2", "речь"));
        pipeline::write_transcript(&dir, &make_transcript(expected)).expect("транскрипт записан");

        // Пограничная реплика ушла к третьему спикеру: размеры кластеров
        // те же (10 и 1), доля главного не изменилась — это в допуске.
        let mut actual = Vec::new();
        for _ in 0..10 {
            actual.push(make_utterance("00:00:01.000", "S1", "речь"));
        }
        actual.push(make_utterance("00:00:02.000", "S3", "речь"));
        pipeline::write_transcript(&other, &make_transcript(actual)).expect("транскрипт записан");

        let report = compare(&other, &dir, &Tolerance::default()).expect("сравнение выполнено");
        assert!(report.is_ok(), "смена спикера в допуске: {:?}", report.regressions);
        assert!(
            report.notes.iter().any(|n| n.contains("сменился спикер")),
            "смена спикера попала в заметки: {:?}",
            report.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn compare_tolerates_ocr_noise_within_ratio() {
        let dir = std::env::temp_dir().join(format!("asisay-regress-ocr-{}", std::process::id()));
        let other = dir.with_extension("other");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
        std::fs::create_dir_all(&dir).expect("каталог создан");
        std::fs::create_dir_all(&other).expect("каталог создан");

        let mut expected = Vec::new();
        let mut actual = Vec::new();
        for i in 1..=10 {
            expected.push(make_scene(
                i,
                "00:00:00.000",
                "00:01:00.000",
                "конвертер xlsx в csv",
                1,
            ));
            // Одна сцена из десяти отличается сильно — 10 % в допуске.
            let ocr = if i == 3 {
                "совсем другой текст на экране"
            } else {
                "конвертер xlsx в csv"
            };
            actual.push(make_scene(i, "00:00:00.000", "00:01:00.000", ocr, 1));
        }
        pipeline::write_scenes(&dir, &expected).expect("сцены записаны");
        pipeline::write_scenes(&other, &actual).expect("сцены записаны");

        let report = compare(&other, &dir, &Tolerance::default()).expect("сравнение выполнено");
        assert!(report.is_ok(), "OCR-шум в допуске: {:?}", report.regressions);
        assert!(
            report.notes.iter().any(|n| n.contains("OCR")),
            "расхождение OCR попало в заметки: {:?}",
            report.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }
}
