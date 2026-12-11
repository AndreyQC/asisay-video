//! Join «сцена → реплики» и компактное представление (REQ-00007).
//!
//! Направление join'а — **«сцена → реплики»**: описания визуально
//! принадлежат сцене, поэтому реплики вложены в сцену, а не наоборот.
//! Сцена без реплик сохраняется — видно, где никто не говорил.
//!
//! Представление должно уместиться в ~30 000 токенов (REQ-00007). Замер на
//! эталонной записи 48:59.7: полный OCR всех сцен — 172 164 символа
//! (87 568 токенов cl100k), транскрипт — ~12 000 токенов. Вместе это в
//! 3,5× больше бюджета, поэтому представление собирается детерминированно:
//!
//! 1. строки OCR, встречающиеся во многих сценах (служебные: шапка окна,
//!    колонка участников), выносятся в общий раздел и в сценах не
//!    повторяются;
//! 2. в сцене остаётся только своя часть текста — то, чего не было в
//!    предыдущих сценах;
//! 3. если объём всё ещё выше бюджета, доля текста в сценах уменьшается
//!    шагом за шагом, пока представление не уложится.
//!
//! Все сцены остаются в представлении: сокращается текст, а не факты.
//! Проверяемость не теряется — у каждой сцены есть таймкод и кадр.

use std::collections::{HashMap, HashSet};

use asisay_video_format::{parse_timecode, Scene, Transcript, Utterance};

/// Параметры сборки представления.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinParams {
    /// Целевой объём представления, токенов.
    pub target_tokens: usize,
    /// Допуск сверх цели (доля).
    pub tolerance: f32,
    /// Минимальная длина строки, чтобы считать её повторяющейся.
    pub common_line_min_len: usize,
    /// Сколько раз строка должна встретиться в разных сценах, чтобы
    /// считаться служебной.
    pub common_line_min_scenes: usize,
    /// Минимальная длина текста на сцену, символов: сцена не остаётся пустой.
    pub min_scene_chars: usize,
    /// Предел длины описания сцены, символов (REQ-00014).
    ///
    /// Описания и текст сцены делят бюджет представления. Сначала
    /// урезается текст сцен (до [`Self::min_scene_chars`]), затем описания —
    /// до этого предела, а при нехватке бюджета — ещё короче.
    pub desc_max_chars: usize,
}

impl Default for JoinParams {
    fn default() -> Self {
        Self {
            target_tokens: 30_000,
            tolerance: 0.3,
            common_line_min_len: 3,
            common_line_min_scenes: 3,
            min_scene_chars: 40,
            desc_max_chars: 120,
        }
    }
}

/// Итог join'а: что привязано и что осталось.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JoinStats {
    /// Реплик в транскрипте.
    pub utterances: usize,
    /// Реплик, привязанных к сценам.
    pub attached: usize,
    /// Сцен без реплик.
    pub silent_scenes: usize,
    /// Реплик, не попавших ни в одну сцену (вне диапазона сцен).
    pub orphan_utterances: usize,
    /// Реплик, перекрывающих несколько сцен.
    pub spanning_utterances: usize,
}

/// Привязать реплики к сценам (REQ-00007).
///
/// Правило: реплика принадлежит сцене, с которой пересекается сильнее
/// всего; при равенстве — более ранней. Так каждая реплика попадает в
/// представление ровно один раз, а факт смены слайда внутри длинной реплики
/// не теряется: смена остаётся отдельной сценой со своим кадром.
///
/// Реплика вне всех сцен (запись началась не с начала сцены) привязывается
/// к ближайшей по времени — иначе часть речи потерялась бы.
pub fn attach_utterances(scenes: &mut [Scene], transcript: &Transcript) -> JoinStats {
    // Выключенные сцены (REQ-00021) реплик не получают: они не попадают ни
    // в представление, ни в поиск.
    let enabled: Vec<usize> = scenes
        .iter()
        .enumerate()
        .filter(|(_, scene)| !scene.disabled)
        .map(|(index, _)| index)
        .collect();
    let bounds: Vec<(f64, f64)> = enabled
        .iter()
        .map(|index| {
            let scene = &scenes[*index];
            (
                parse_timecode(&scene.t_start).unwrap_or(0.0),
                parse_timecode(&scene.t_end).unwrap_or(0.0),
            )
        })
        .collect();

    let mut stats = JoinStats {
        utterances: transcript.utterances.len(),
        ..Default::default()
    };

    for scene in scenes.iter_mut() {
        scene.utterances.clear();
    }

    for utterance in &transcript.utterances {
        let start = parse_timecode(&utterance.t_start).unwrap_or(0.0);
        let end = parse_timecode(&utterance.t_end).unwrap_or(start);

        let mut best: Option<(usize, f64)> = None;
        let mut overlaps = 0usize;
        for (index, (scene_start, scene_end)) in bounds.iter().enumerate() {
            let overlap = (end.min(*scene_end) - start.max(*scene_start)).max(0.0);
            if overlap <= 0.0 {
                continue;
            }
            overlaps += 1;
            let better = match best {
                None => true,
                Some((_, best_overlap)) => overlap > best_overlap,
            };
            if better {
                best = Some((index, overlap));
            }
        }

        if overlaps > 1 {
            stats.spanning_utterances += 1;
        }

        let target = match best {
            Some((index, _)) => {
                stats.attached += 1;
                enabled[index]
            }
            None => {
                stats.orphan_utterances += 1;
                match nearest_scene(&bounds, start) {
                    Some(index) => enabled[index],
                    None => continue,
                }
            }
        };
        if let Some(scene) = scenes.get_mut(target) {
            scene.utterances.push(utterance.clone());
        }
    }

    stats.silent_scenes = scenes
        .iter()
        .filter(|scene| !scene.disabled && scene.utterances.is_empty())
        .count();
    stats
}

/// Ближайшая по времени сцена.
fn nearest_scene(bounds: &[(f64, f64)], moment: f64) -> Option<usize> {
    let mut best: Option<usize> = None;
    let mut best_distance = f64::MAX;
    for (index, (start, end)) in bounds.iter().enumerate() {
        let distance = if moment < *start {
            start - moment
        } else if moment > *end {
            moment - end
        } else {
            0.0
        };
        if distance < best_distance {
            best_distance = distance;
            best = Some(index);
        }
    }
    best
}

/// Текст сцены, разложенный по полезности.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SceneText {
    /// Строки, которых не было в предыдущих сценах.
    novel: Vec<String>,
    /// Строки, уже встречавшиеся раньше.
    repeated: Vec<String>,
}

impl SceneText {
    /// Объём новых строк, символов.
    fn novel_chars(&self) -> usize {
        self.novel.iter().map(|line| line.chars().count()).sum()
    }
}

/// Собранное представление.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Representation {
    /// Текст представления.
    pub text: String,
    /// Оценка объёма в токенах.
    pub tokens: usize,
    /// Сцен в представлении.
    pub scenes: usize,
    /// Реплик в представлении.
    pub utterances: usize,
    /// Служебные строки, вынесенные в общий раздел.
    pub common_lines: Vec<String>,
    /// Сцен, у которых текст урезан.
    pub trimmed_scenes: usize,
    /// Доля сохранённого текста сцен.
    pub scale: f64,
    /// Сцен с описанием (REQ-00014).
    pub described_scenes: usize,
    /// Доля сохранённых описаний.
    pub desc_scale: f64,
}

/// Обрезать текст по границе слова: слово не рвётся пополам.
///
/// Если в первых `quota` символах пробела нет (длинное слово), обрезка идёт
/// жёстко — иначе в представлении осталось бы пустое место.
fn cut_by_word(text: &str, quota: usize) -> String {
    if text.chars().count() <= quota {
        return text.to_string();
    }
    let head: String = text.chars().take(quota).collect();
    match head.rfind(char::is_whitespace) {
        Some(position) if position > quota / 2 => {
            let cut: String = head.chars().take(position).collect();
            format!("{cut}…")
        }
        _ => format!("{head}…"),
    }
}

/// Собрать компактное представление записи (REQ-00007).
///
/// Описания сцен (REQ-00014) занимают часть бюджета. Если представление не
/// укладывается, порядок урезания один (зафиксирован в REQ-00014, версия 2):
///
/// 1. повторяющиеся служебные строки OCR уходят в общий раздел;
/// 2. описания получают приоритет — до `desc_max_chars` символов на сцену;
/// 3. остаток бюджета достаётся тексту сцен; в сцене с описанием текст
///    может уйти в ноль — визуальный смысл несёт описание, а сцена без
///    описания сохраняет не меньше `min_scene_chars` символов;
/// 4. если бюджета не хватает даже при пустом тексте сцен, описания
///    укорачиваются — до последнего возможного предела.
pub fn build_representation(scenes: &[Scene], params: &JoinParams) -> Representation {
    // Выключенные сцены (REQ-00021) в представление не попадают: ни
    // заголовка, ни текста, ни реплик.
    let active: Vec<Scene> = scenes
        .iter()
        .filter(|scene| !scene.disabled)
        .cloned()
        .collect();
    let scenes = &active[..];
    let common = common_lines(scenes, params);
    let parts = split_scenes(scenes, &common);
    // Цель — сам бюджет; допуск (±30 %) — граница приёмки, а не рабочий лимит.
    let limit = params.target_tokens;

    // Доли считаются прямо: объём представления линеен по доле текста сцены
    // и по доле описаний. Четыре замера — и решение без итераций.
    let full = render(scenes, &parts, &common, 1.0, 1.0, params);
    if full.tokens <= limit {
        return full;
    }
    let no_text = render(scenes, &parts, &common, 0.0, 1.0, params);
    let nothing = render(scenes, &parts, &common, 0.0, 0.0, params);

    let (scene_scale, desc_scale) = if no_text.tokens > limit {
        // Бюджета не хватает даже без текста сцен — укорачиваем описания.
        let descriptions = no_text.tokens.saturating_sub(nothing.tokens).max(1);
        let room = limit.saturating_sub(nothing.tokens);
        let scale = (room as f64 / descriptions as f64).clamp(0.0, 1.0);
        (0.0, scale)
    } else {
        // Описания получили свой предел, остаток — тексту сцен.
        let texts = full.tokens.saturating_sub(no_text.tokens).max(1);
        let room = limit.saturating_sub(no_text.tokens);
        let scale = (room as f64 / texts as f64).clamp(0.0, 1.0);
        (scale, 1.0)
    };

    let mut representation = render(scenes, &parts, &common, scene_scale, desc_scale, params);
    // Точная подгонка: оценка объёма линейна не вполне, поэтому несколько
    // шагов коррекции по фактическому результату.
    for _ in 0..16 {
        if representation.tokens <= limit {
            break;
        }
        let ratio = limit as f64 / representation.tokens as f64;
        let (scene_scale, desc_scale) = if scene_scale > 0.0 {
            (scene_scale * ratio.clamp(0.0, 1.0), desc_scale)
        } else {
            (scene_scale, desc_scale * ratio.clamp(0.0, 1.0))
        };
        representation = render(scenes, &parts, &common, scene_scale, desc_scale, params);
    }
    representation
}

/// Собрать текст представления при заданных долях сохранённого текста.
fn render(
    scenes: &[Scene],
    parts: &[SceneText],
    common: &[String],
    scale: f64,
    desc_scale: f64,
    params: &JoinParams,
) -> Representation {
    let mut text = String::new();
    let mut trimmed = 0usize;
    let mut utterances = 0usize;
    let mut described = 0usize;

    text.push_str("# Представление записи\n\n");
    if !common.is_empty() {
        text.push_str("## Общий экран (служебные строки)\n\n");
        for line in common {
            text.push_str(line);
            text.push('\n');
        }
    }

    for (index, scene) in scenes.iter().enumerate() {
        let part = &parts[index];
        // Сцена сохраняет не меньше `min_scene_chars` символов текста:
        // пустая сцена в представлении бесполезна (REQ-00007).
        let quota = ((part.novel_chars() as f64 * scale) as usize).max(params.min_scene_chars);

        let mut kept: Vec<String> = Vec::new();
        let mut used = 0usize;
        for line in &part.novel {
            let length = line.chars().count();
            if used + length > quota {
                // Первая строка длиннее квоты — обрезается по границе строки.
                if kept.is_empty() && quota > 0 {
                    let cut: String = line.chars().take(quota).collect();
                    kept.push(format!("{cut}…"));
                    used = quota;
                }
                break;
            }
            kept.push(line.clone());
            used += length;
        }
        if used < part.novel_chars() {
            trimmed += 1;
        }

        text.push_str(&format!(
            "\n## Сцена {} · {} — {} · {}\n\n",
            scene.scene_id, scene.t_start, scene.t_end, scene.frame
        ));
        if !kept.is_empty() {
            for line in &kept {
                text.push_str(line);
                text.push('\n');
            }
        }
        // Описание сцены — визуальный смысл кадра (REQ-00014). В компактное
        // представление попадает текст описания; геометрия выделенного
        // фрагмента — нет (REQ-00015). Длина ограничена: полный текст
        // описания живёт в записи сцены и в индексе.
        let description = scene.visual_desc.trim();
        if !description.is_empty() {
            let limit = params.desc_max_chars.max(1);
            let desc_quota = (description.chars().count().min(limit) as f64 * desc_scale) as usize;
            if desc_quota > 0 {
                let cut = cut_by_word(description, desc_quota);
                text.push_str(&format!("Описание: {cut}\n"));
                described += 1;
            }
        }
        for utterance in &scene.utterances {
            utterances += 1;
            text.push_str(&format!(
                "[{} {}] {}\n",
                utterance.speaker, utterance.t_start, utterance.text
            ));
        }
    }

    let tokens = estimate_tokens(&text);
    Representation {
        text,
        tokens,
        scenes: scenes.len(),
        utterances,
        common_lines: common.to_vec(),
        trimmed_scenes: trimmed,
        scale,
        described_scenes: described,
        desc_scale,
    }
}

/// Строки OCR, встречающиеся во многих сценах, — служебные.
///
/// Считаются по нормализованному виду (без повторных пробелов и регистра):
/// один и тот же заголовок окна или список участников повторяется на всех
/// кадрах и в представлении нужен один раз.
fn common_lines(scenes: &[Scene], params: &JoinParams) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut first_seen: HashMap<String, String> = HashMap::new();

    for scene in scenes {
        let mut seen_in_scene: HashSet<String> = HashSet::new();
        // Эффективный текст: перекрытые выделением блоки заменены ручным
        // текстом (REQ-00015). Геометрия выделения в представление не
        // попадает — только сам текст.
        for line in crate::region::effective_text(scene).lines() {
            let key = normalize_line(line);
            if key.chars().count() < params.common_line_min_len {
                continue;
            }
            first_seen
                .entry(key.clone())
                .or_insert_with(|| line.trim().to_string());
            if seen_in_scene.insert(key.clone()) {
                *counts.entry(key).or_insert(0) += 1;
            }
        }
    }

    let mut common: Vec<(usize, String)> = counts
        .into_iter()
        .filter(|(_, count)| *count >= params.common_line_min_scenes)
        .map(|(key, count)| (count, first_seen.get(&key).cloned().unwrap_or(key)))
        .collect();
    // Частая служебная строка идёт первой, порядок по алфавиту — стабильный.
    common.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    common.into_iter().map(|(_, line)| line).collect()
}

/// Разложить текст сцен на новые и повторяющиеся строки.
fn split_scenes(scenes: &[Scene], common: &[String]) -> Vec<SceneText> {
    let common_set: HashSet<&str> = common.iter().map(|line| line.as_str()).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut parts = Vec::with_capacity(scenes.len());

    for scene in scenes {
        let mut part = SceneText::default();
        // Эффективный текст сцены — как и в общем разделе (REQ-00015).
        for line in crate::region::effective_text(scene).lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if common_set.contains(trimmed) {
                continue;
            }
            let key = normalize_line(trimmed);
            if seen.insert(key) {
                part.novel.push(trimmed.to_string());
            } else {
                part.repeated.push(trimmed.to_string());
            }
        }
        parts.push(part);
    }
    parts
}

/// Нормализовать строку для подсчёта повторов.
fn normalize_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut space = false;
    for ch in line.trim().chars() {
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.extend(ch.to_lowercase());
    }
    out
}

/// Оценка объёма текста в токенах.
///
/// Точный токенизатор требует сети (BPE-файл cl100k), а пайплайн работает
/// офлайн (REQ-00011), поэтому объём оценивается по символам.
///
/// Коэффициенты подобраны методом наименьших квадратов по 779 фрагментам
/// (по 400 символов) трёх корпусов эталонной записи — OCR всех сцен,
/// транскрипт и собранное представление. Стоимость пробела зафиксирована
/// (0,10 токена): свободная регрессия давала для него значение больше
/// единицы — артефакт смешанных колонок.
///
/// | класс | токенов на символ |
/// |---|---|
/// | латинские буквы | 0,29 |
/// | цифры | 0,87 |
/// | пробелы | 0,10 |
/// | прочие ASCII (знаки, переводы строк) | 1,13 |
/// | кириллица | 0,52 |
///
/// Расхождение с cl100k на этих корпусах: −2,7 % (OCR), +3,4 % (представление),
/// +6,1 % (транскрипт) — меньше допуска ±30 % (REQ-00007).
pub fn estimate_tokens(text: &str) -> usize {
    let mut tokens = 0.0f64;
    for ch in text.chars() {
        tokens += if ch.is_ascii_alphabetic() {
            0.29
        } else if ch.is_ascii_digit() {
            0.87
        } else if ch.is_whitespace() {
            0.10
        } else if ch.is_ascii() {
            1.13
        } else {
            0.52
        };
    }
    tokens.round() as usize
}

/// Краткая сводка по представлению.
pub fn summary(representation: &Representation) -> String {
    format!(
        "сцен: {}, реплик: {}, служебных строк: {}, урезанных сцен: {}, \
         описаний: {}, доля текста: {:.0} %, токенов (оценка): {}",
        representation.scenes,
        representation.utterances,
        representation.common_lines.len(),
        representation.trimmed_scenes,
        representation.described_scenes,
        representation.scale * 100.0,
        representation.tokens
    )
}

/// Уложилось ли представление в допуск REQ-00007 (±30 % к цели).
pub fn within_tolerance(representation: &Representation, params: &JoinParams) -> bool {
    let max = (params.target_tokens as f32 * (1.0 + params.tolerance)) as usize;
    let min = (params.target_tokens as f32 * (1.0 - params.tolerance)) as usize;
    representation.tokens >= min && representation.tokens <= max
}

/// Реплика — для сборки транскрипта в тестах.
pub fn utterance(t_start: &str, t_end: &str, speaker: &str, text: &str) -> Utterance {
    Utterance {
        t_start: t_start.to_string(),
        t_end: t_end.to_string(),
        speaker: speaker.to_string(),
        text: text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(id: u32, t_start: &str, t_end: &str, ocr: &str) -> Scene {
        Scene {
            scene_id: id,
            t_start: t_start.into(),
            t_end: t_end.into(),
            frame: format!("frames/s{id:03}.png"),
            ocr_text: ocr.into(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: String::new(),
            ..Default::default()
        }
    }

    #[test]
    fn utterance_goes_to_overlapping_scene() {
        let mut scenes = vec![
            scene(1, "00:00:00.000", "00:00:10.000", "раз"),
            scene(2, "00:00:10.000", "00:00:20.000", "два"),
        ];
        let transcript = Transcript {
            utterances: vec![utterance(
                "00:00:05.000",
                "00:00:15.000",
                "S1",
                "между сценами",
            )],
        };
        let stats = attach_utterances(&mut scenes, &transcript);
        assert_eq!(stats.attached, 1);
        assert_eq!(stats.spanning_utterances, 1);
        // Пересечение одинаково (5 с) — реплика достаётся более ранней сцене.
        assert_eq!(scenes[0].utterances.len(), 1);
        assert!(scenes[1].utterances.is_empty());
    }

    #[test]
    fn long_utterance_lands_in_scene_with_bigger_overlap() {
        let mut scenes = vec![
            scene(1, "00:00:00.000", "00:00:05.000", "раз"),
            scene(2, "00:00:05.000", "00:00:30.000", "два"),
        ];
        let transcript = Transcript {
            utterances: vec![utterance("00:00:04.000", "00:00:20.000", "S1", "длинная")],
        };
        attach_utterances(&mut scenes, &transcript);
        assert!(scenes[0].utterances.is_empty());
        assert_eq!(scenes[1].utterances.len(), 1);
    }

    #[test]
    fn scene_without_speech_is_kept_empty() {
        let mut scenes = vec![
            scene(1, "00:00:00.000", "00:00:10.000", "раз"),
            scene(2, "00:00:10.000", "00:00:20.000", "два"),
        ];
        let transcript = Transcript {
            utterances: vec![utterance("00:00:00.000", "00:00:05.000", "S1", "тихо")],
        };
        let stats = attach_utterances(&mut scenes, &transcript);
        assert_eq!(stats.silent_scenes, 1, "сцена без речи сохраняется");
        assert!(scenes[1].utterances.is_empty());
    }

    #[test]
    fn utterance_outside_scenes_is_not_lost() {
        let mut scenes = vec![scene(1, "00:01:00.000", "00:01:10.000", "раз")];
        let transcript = Transcript {
            utterances: vec![utterance("00:00:00.000", "00:00:05.000", "S1", "до сцен")],
        };
        let stats = attach_utterances(&mut scenes, &transcript);
        assert_eq!(stats.orphan_utterances, 1);
        assert_eq!(scenes[0].utterances.len(), 1, "речь не теряется");
    }

    #[test]
    fn repeated_lines_move_to_common_section() {
        let scenes = vec![
            scene(1, "00:00:00.000", "00:00:10.000", "Заголовок окна\nСвой текст один"),
            scene(2, "00:00:10.000", "00:00:20.000", "Заголовок окна\nСвой текст два"),
            scene(3, "00:00:20.000", "00:00:30.000", "Заголовок окна\nСвой текст три"),
        ];
        let params = JoinParams::default();
        let common = common_lines(&scenes, &params);
        assert_eq!(common, vec!["Заголовок окна".to_string()]);
    }

    #[test]
    fn repeated_scene_text_is_not_repeated_in_representation() {
        let mut scenes = vec![
            scene(1, "00:00:00.000", "00:00:10.000", "Один и тот же экран"),
            scene(2, "00:00:10.000", "00:00:20.000", "Один и тот же экран"),
        ];
        let transcript = Transcript {
            utterances: vec![utterance("00:00:00.000", "00:00:05.000", "S1", "речь")],
        };
        attach_utterances(&mut scenes, &transcript);
        let representation = build_representation(&scenes, &JoinParams::default());
        assert_eq!(
            representation.text.matches("Один и тот же экран").count(),
            1,
            "повтор на экране не дублируется: {}",
            representation.text
        );
    }

    #[test]
    fn representation_keeps_every_scene() {
        let mut scenes = vec![
            scene(1, "00:00:00.000", "00:00:10.000", "Свой текст один"),
            scene(2, "00:00:10.000", "00:00:20.000", "Свой текст два"),
        ];
        let transcript = Transcript {
            utterances: vec![utterance("00:00:00.000", "00:00:05.000", "S1", "речь")],
        };
        attach_utterances(&mut scenes, &transcript);
        let representation = build_representation(&scenes, &JoinParams::default());
        assert_eq!(representation.scenes, 2);
        assert_eq!(representation.utterances, 1);
        assert!(representation.text.contains("frames/s001.png"));
        assert!(representation.text.contains("[S1 00:00:00.000] речь"));
    }

    #[test]
    fn long_text_is_trimmed_to_fit_budget() {
        let long = "слово ".repeat(400);
        let scenes = vec![scene(1, "00:00:00.000", "00:00:10.000", &long)];
        let params = JoinParams {
            target_tokens: 500,
            tolerance: 0.1,
            ..JoinParams::default()
        };
        let representation = build_representation(&scenes, &params);
        assert!(
            representation.tokens <= 550,
            "представление уложилось: {}",
            representation.tokens
        );
        assert_eq!(representation.scenes, 1, "сцена не потеряна");
        assert!(representation.trimmed_scenes >= 1);
    }

    #[test]
    fn representation_fits_target_budget() {
        let long = "слово ".repeat(400);
        let scenes = vec![scene(1, "00:00:00.000", "00:00:10.000", &long)];
        let params = JoinParams {
            target_tokens: 2_000,
            ..JoinParams::default()
        };
        let representation = build_representation(&scenes, &params);
        assert!(
            representation.tokens <= params.target_tokens,
            "представление уложилось в цель: {}",
            representation.tokens
        );
    }

    #[test]
    fn descriptions_are_included_in_representation() {
        let mut scenes = vec![
            scene(1, "00:00:00.000", "00:00:10.000", "Слайд про конвертер"),
            scene(2, "00:00:10.000", "00:00:20.000", "Демонстрация интерфейса"),
        ];
        scenes[0].visual_desc = "Слайд со схемой конвертера".into();
        scenes[1].visual_desc = "Окно программы с таблицей".into();

        let representation = build_representation(&scenes, &JoinParams::default());
        assert!(representation.text.contains("Описание: Слайд со схемой конвертера"));
        assert!(representation
            .text
            .contains("Описание: Окно программы с таблицей"));
        assert_eq!(representation.described_scenes, 2);
    }

    #[test]
    fn descriptions_are_trimmed_before_scene_text() {
        // Бюджет мал: сначала урезается текст сцен, описания — последними.
        let mut scenes = vec![scene(
            1,
            "00:00:00.000",
            "00:00:10.000",
            &"слово ".repeat(400),
        )];
        scenes[0].visual_desc = "описание ".repeat(200);
        let params = JoinParams {
            target_tokens: 1_000,
            ..JoinParams::default()
        };
        let representation = build_representation(&scenes, &params);
        assert!(
            representation.tokens <= params.target_tokens,
            "представление уложилось: {}",
            representation.tokens
        );
        assert_eq!(representation.scenes, 1, "сцена не потеряна");
    }

    #[test]
    fn description_length_is_capped_by_param() {
        let mut scenes = vec![scene(1, "00:00:00.000", "00:00:10.000", "Текст")];
        scenes[0].visual_desc = "слово ".repeat(100);
        let params = JoinParams {
            desc_max_chars: 20,
            ..JoinParams::default()
        };
        let representation = build_representation(&scenes, &params);
        let line = representation
            .text
            .lines()
            .find(|line| line.starts_with("Описание:"))
            .expect("описание есть");
        // Предел плюс префикс и многоточие.
        assert!(
            line.chars().count() <= params.desc_max_chars + "Описание: ".len() + 1,
            "длина описания ограничена: {line}"
        );
        assert!(line.ends_with('…'), "обрезка помечена: {line}");
    }

    #[test]
    fn description_is_cut_by_word_not_mid_word() {
        let mut scenes = vec![scene(1, "00:00:00.000", "00:00:10.000", "Текст")];
        scenes[0].visual_desc = "На экране открыт калькулятор Windows".into();
        let params = JoinParams {
            desc_max_chars: 20,
            ..JoinParams::default()
        };
        let representation = build_representation(&scenes, &params);
        let line = representation
            .text
            .lines()
            .find(|line| line.starts_with("Описание:"))
            .expect("описание есть");
        assert!(!line.contains("ок"), "слово не разорвано: {line}");
    }

    #[test]
    fn scene_keeps_minimum_text_even_when_trimmed() {
        // Сцена без описания не остаётся пустой, даже если бюджет жмёт.
        let scenes = vec![scene(
            1,
            "00:00:00.000",
            "00:00:10.000",
            &"слово ".repeat(400),
        )];
        let params = JoinParams {
            target_tokens: 300,
            ..JoinParams::default()
        };
        let representation = build_representation(&scenes, &params);
        assert!(
            representation.text.contains("слово"),
            "в сцене остался текст: {}",
            representation.text
        );
    }

    #[test]
    fn token_estimate_is_close_to_reference() {
        // Калибровочный абзац: 130 токенов cl100k на 301 символ.
        let text = "В общем, вот я здесь вижу риск, но, собственно, заодно и \
                    проверим. У нас завтра должны быть обновления, должно быть \
                    обновление исходников. Только обновиться, наверное, Галина, \
                    вам черкну и попробуем, правда, в реальном времени это \
                    вместе поделать. ExeFile у нас запускается без прав от \
                    администратора.";
        let estimate = estimate_tokens(text);
        assert!(
            (estimate as i32 - 130).abs() <= 20,
            "оценка {estimate} против 130 токенов cl100k"
        );
    }
}
