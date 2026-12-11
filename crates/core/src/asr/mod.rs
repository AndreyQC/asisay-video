//! Распознавание речи и диаризация (REQ-00006, REQ-00010).
//!
//! Транскрипт генерируется пайплайном: готового транскрипта записи нет.
//! Движок — `sherpa-onnx`: Whisper (`large-v3-turbo`), silero VAD и
//! эмбеддинги спикера. Всё офлайн и локально (REQ-00011).
//!
//! Порядок прогона:
//!
//! 1. декод аудио — 16 кГц, моно, f32 PCM (REQ-00006);
//! 2. VAD — режет тишину, пауза ≥ 0,6 с разрывает реплику;
//! 3. распознавание каждого куска речи Whisper'ом;
//! 4. эмбеддинги голоса и кластеризация — спикер у каждой реплики
//!    (REQ-00010, диаризация обязательна и выполняется в том же прогоне).
//!
//! Про initial prompt: в `sherpa-onnx` у Whisper нет поля prompt (в отличие
//! от `whisper.cpp`), поэтому термины домена применяются детерминированной
//! нормализацией распознанного текста — вхождения термина приводятся к
//! каноническому написанию (`xlsx` → `XLSX`). Смысл требования — «имена и
//! сокращения распознаются верно» — при этом сохраняется.

pub mod audio;
pub mod cluster;
pub mod models;
pub mod speaker;
pub mod vad;
pub mod whisper;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use asisay_video_format::{format_timecode, Transcript, Utterance};

use crate::scene::FfmpegTools;
use crate::PipelineError;

/// Частота дискретизации аудио для ASR: 16 кГц (REQ-00006).
pub const SAMPLE_RATE: i32 = 16_000;

/// Параметры распознавания.
#[derive(Debug, Clone, PartialEq)]
pub struct AsrParams {
    /// Модель распознавания (для метаданных).
    pub model: String,
    /// Язык распознавания — фиксируется явно (`ru`).
    pub language: String,
    /// Задача Whisper: `transcribe` (не `translate`).
    pub task: String,
    /// Термины домена — эквивалент initial prompt (REQ-00006).
    ///
    /// Формат: термины через запятую; у термина можно указать варианты
    /// написания через `|` — `XLSX|xlsx|excel`. Варианты без канонического
    /// написания приводятся к нему; термины со строчными буквами не
    /// меняются — так не портится заглавная буква в начале предложения.
    pub initial_prompt: String,
    /// Диаризация обязательна (REQ-00010).
    pub diarize: bool,
    /// Каталог моделей.
    pub models_dir: PathBuf,
    /// Число потоков ONNX Runtime.
    pub num_threads: i32,
    /// Порог VAD: уверенность, что в окне есть речь.
    pub vad_threshold: f32,
    /// Минимальная тишина между репликами, мс (REQ-00006: пауза ≥ 0,6 с).
    pub vad_min_silence_ms: f32,
    /// Минимальная длительность речи, мс.
    ///
    /// 800 мс: щелчки и шум короче не становятся репликами — иначе в
    /// транскрипт попадают обрывки вроде «Суб», а декодер обрывает их по
    /// лимиту токенов.
    pub vad_min_speech_ms: f32,
    /// Максимальная длительность непрерывной речи, с — длинные куски режутся.
    ///
    /// 15 с: кусок длиннее — это уже несколько говорящих, и спикер такого
    /// куска определяется неверно.
    pub vad_max_speech_s: f32,
    /// Порог сходства голосов (косинус) для кластеризации.
    ///
    /// Подобран по эталонной записи: 0,45 — устойчивое разделение на
    /// голоса, ниже голоса сливаются, выше — дробятся.
    pub speaker_threshold: f32,
    /// Окно, из которого считается эмбеддинг голоса, с.
    ///
    /// 2 с: окно короче даёт нестабильный эмбеддинг (голос дробится на
    /// несколько спикеров), длиннее — эмбеддинги сливаются.
    pub speaker_window_s: f32,
    /// Шаг окна эмбеддинга, с.
    pub speaker_hop_s: f32,
    /// Максимум разных голосов в записи.
    pub max_speakers: usize,
    /// Лимит токенов распознавания в секунду речи.
    ///
    /// У `sherpa-onnx` по умолчанию 6 — на русском текст обрывается на
    /// середине фразы. 12 — с запасом для обычной речи.
    pub max_tokens_per_second: i32,
    /// Хвостовой паддинг для Whisper, в кадрах (1 кадр = 10 мс).
    ///
    /// 1000 — дефолт `sherpa-onnx`: 10 с тишины в конце куска. Этого хватает,
    /// чтобы декодер нашёл конец текста.
    ///
    /// Значение 30 000 (паддинг до 30 с) иногда советуют как лекарство от
    /// «зацикливания» Whisper (k2-fsa/sherpa-onnx #633), но оно утяжеляет
    /// каждый кусок до полных 30 с: на эталонной записи прогон занимает
    /// 114 с вместо 75 с. Оставлено как запасной вариант.
    pub whisper_tail_paddings: i32,
    /// Куда выгрузить эмбеддинги окон речи (JSON) — для офлайн-разбора
    /// кластеризации.
    ///
    /// Задача 20261129_653: правка порога и алгоритма разделения голосов
    /// иначе проверяется только полным прогоном ASR (≈20–25 мин на эталон).
    /// С дампом эмбеддинги пересчитываются офлайн за секунды.
    ///
    /// `None` — не выгружать (обычный режим).
    pub speaker_dump_embeddings: Option<PathBuf>,
}

impl Default for AsrParams {
    fn default() -> Self {
        Self {
            model: "large-v3-turbo".to_string(),
            language: "ru".to_string(),
            task: "transcribe".to_string(),
            initial_prompt: DEFAULT_TERMS.to_string(),
            diarize: true,
            models_dir: models::models_dir(),
            num_threads: default_threads(),
            vad_threshold: 0.5,
            vad_min_silence_ms: 600.0,
            vad_min_speech_ms: 800.0,
            vad_max_speech_s: 15.0,
            speaker_threshold: 0.45,
            speaker_window_s: 2.0,
            speaker_hop_s: 1.0,
            max_speakers: 8,
            max_tokens_per_second: 12,
            whisper_tail_paddings: 1_000,
            speaker_dump_embeddings: None,
        }
    }
}

/// Термины домена по умолчанию — сокращения и имена, которые распознаются
/// неверно без подсказки (REQ-00006).
pub const DEFAULT_TERMS: &str = "XLSX|CSV|PicOS|SOS|ONLYOFFICE|LibreOffice|OCR|API|JSON|XML";

/// Фразы, которые Whisper выдаёт вместо речи.
///
/// Известная галлюцинация Whisper: на тишине, музыке и шуме декодер выдаёт
/// устойчивую фразу вместо распознавания. REQ-00006 требует, чтобы в паузах
/// не появлялось выдуманных реплик, поэтому такие тексты в транскрипт не
/// идут.
pub const HALLUCINATIONS: &[&str] = &[
    "субтитры создавал",
    "субтитры сделал",
    "субтитры создал",
    "субтитры в зеркале отражаются",
    "please subscribe to my channel",
    "thanks for watching",
];

/// Галлюцинации, совпадающие целиком.
///
/// Отдельный список: эти фразы встречаются в живой речи («спасибо за
/// просмотр» — про видео, которое обсуждают), и отбрасывать нужно только
/// точное совпадение.
pub const HALLUCINATIONS_EXACT: &[&str] = &["спасибо за просмотр"];

/// Является ли текст известной галлюцинацией Whisper.
///
/// Галлюцинация приходит и обрезанной («Субтитры создавал D» — декодер
/// остановился по лимиту токенов), поэтому длинные фразы сверяются по
/// началу, а короткие — целиком.
pub fn is_hallucination(text: &str) -> bool {
    let normalized = text.trim().to_lowercase();
    if normalized.is_empty() {
        return false;
    }
    HALLUCINATIONS
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
        || HALLUCINATIONS_EXACT.contains(&normalized.as_str())
}

/// Число потоков ONNX Runtime по умолчанию: ядра, но не больше 8.
fn default_threads() -> i32 {
    std::thread::available_parallelism()
        .map(|n| n.get().min(8) as i32)
        .unwrap_or(4)
}

/// Кусок речи внутри выключенной сцены не распознаётся (REQ-00021).
///
/// Отрезок отбрасывается до Whisper — это самая дешёвая точка отсечения и
/// главная экономия времени. Кусок относится к сцене, в которой он
/// начался: кусок, перешагнувший границу, остаётся целиком.
fn in_cut(chunk: &vad::SpeechChunk, cuts: &[(u64, u64)]) -> bool {
    if cuts.is_empty() {
        return false;
    }
    let start_ms = (chunk.start as u64 * 1000) / SAMPLE_RATE as u64;
    cuts.iter()
        .any(|(from, to)| start_ms >= *from && start_ms < *to)
}

/// Термин домена: каноническое написание и варианты.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub canonical: String,
    pub variants: Vec<String>,
}

/// Разобрать initial prompt в список терминов.
pub fn parse_terms(prompt: &str) -> Vec<Term> {
    prompt
        .split(',')
        .filter_map(|part| {
            let mut items = part.split('|').map(str::trim).filter(|s| !s.is_empty());
            let canonical = items.next()?.to_string();
            let variants: Vec<String> = items.map(str::to_string).collect();
            Some(Term {
                canonical,
                variants,
            })
        })
        .filter(|t| !t.canonical.is_empty())
        .collect()
}

/// Привести вхождения терминов домена к каноническому написанию.
///
/// Термины со строчными буквами не трогаются: `Конвертер` в начале фразы
/// остаётся заглавным. Термины с заглавной буквой — сокращения и имена —
/// нормализуются по регистру и по вариантам написания.
pub fn apply_terms(text: &str, terms: &[Term]) -> String {
    let map = term_map(terms);
    if map.is_empty() {
        return text.to_string();
    }

    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            token.push(ch);
        } else {
            flush_token(&mut out, &token, &map);
            // Буфер обязательно сбрасывается: иначе следующий токен
            // накапливает предыдущий и текст раздувается повтором.
            token.clear();
            out.push(ch);
        }
    }
    flush_token(&mut out, &token, &map);
    out
}

/// Таблица замен: ключ — токен в нижнем регистре, значение — канон.
fn term_map(terms: &[Term]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for term in terms {
        // Нормализуем только термины с заглавной буквой: иначе «Конвертер»
        // в начале предложения превратится в «конвертер».
        if !term.canonical.chars().any(|c| c.is_uppercase()) {
            continue;
        }
        map.insert(term.canonical.to_lowercase(), term.canonical.clone());
        for variant in &term.variants {
            map.insert(variant.to_lowercase(), term.canonical.clone());
        }
    }
    map
}

fn flush_token(out: &mut String, token: &str, map: &HashMap<String, String>) {
    if token.is_empty() {
        return;
    }
    match map.get(&token.to_lowercase()) {
        Some(canonical) => out.push_str(canonical),
        None => out.push_str(token),
    }
}

/// Обрезать вырожденный повтор в распознанном тексте.
///
/// Whisper на шумном участке (или на начале фразы с обрывом) иногда
/// «зацикливается»: повторяет один и тот же фрагмент, и каждый следующий
/// повтор длиннее предыдущего. Такой текст бесполезен — в нём нет
/// содержания. Если в тексте один и тот же длинный кусок повторяется
/// дважды, текст обрезается до одной копии этого куска.
///
/// Куски до повтора сохраняются: обрезается только сама петля.
pub fn trim_repetition(text: &str) -> String {
    const MIN_REPEAT_WORDS: usize = 5;
    const MIN_REPEAT_CHARS: usize = 25;

    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < MIN_REPEAT_WORDS * 2 {
        return text.to_string();
    }

    // Ищем наименьший период повтора: две позиции, у которых совпадает
    // начало, — блок между ними и есть петля декодера. Период важно брать
    // минимальный: иначе под повтор попадёт сразу несколько копий.
    let mut best: Option<(usize, usize)> = None;
    for i in 0..words.len() {
        for j in (i + 1)..words.len() {
            let period = j - i;
            let mut common = 0usize;
            while i + common < words.len()
                && j + common < words.len()
                && words[i + common] == words[j + common]
            {
                common += 1;
            }
            // Повтор должен быть длинным — иначе это обычная речь.
            if common < MIN_REPEAT_WORDS {
                continue;
            }
            let unit = words[i..(i + period).min(words.len())].join(" ");
            if unit.len() < MIN_REPEAT_CHARS {
                continue;
            }
            match best {
                Some((_, best_period)) if best_period <= period => {}
                _ => best = Some((i, period)),
            }
        }
    }

    let Some((start, period)) = best else {
        return text.to_string();
    };

    let head = words[..start].join(" ");
    let unit = words[start..(start + period).min(words.len())].join(" ");
    if head.is_empty() {
        // Петля началась с первой фразы — остаётся одна её копия.
        unit
    } else {
        format!("{head} {unit}")
    }
}

/// Распознавание речи видеозаписи: транскрипт с таймкодами и спикерами.
///
/// `sink` — необязательный колбэк прогресса: UI показывает, сколько кусков
/// речи уже распознано (REQ-00002).
pub fn transcribe(
    video: &Path,
    params: &AsrParams,
    tools: &FfmpegTools,
    sink: Option<&crate::progress::ProgressSink>,
) -> Result<Transcript, PipelineError> {
    transcribe_with_cuts(video, params, tools, sink, &[])
}

/// Распознавание речи с выключенными сценами (REQ-00021).
///
/// `cuts` — интервалы выключенных сцен в миллисекундах: куски речи внутри
/// них не распознаются. Это и есть основная экономия времени прогона.
pub fn transcribe_with_cuts(
    video: &Path,
    params: &AsrParams,
    tools: &FfmpegTools,
    sink: Option<&crate::progress::ProgressSink>,
    cuts: &[(u64, u64)],
) -> Result<Transcript, PipelineError> {
    let models = models::ensure_models(&params.models_dir)?;
    let samples = audio::decode(video, tools)?;
    transcribe_samples_with_cuts(&samples, params, &models, sink, cuts)
}

/// Распознавание по готовому аудио — тот же путь, что и у видеозаписи.
///
/// Отдельная точка входа нужна для тестов и для повторного прогона ASR без
/// повторного декода (REQ-00009: слои пересобираются отдельно).
pub fn transcribe_samples(
    samples: &[f32],
    params: &AsrParams,
    models: &models::AsrModels,
    sink: Option<&crate::progress::ProgressSink>,
) -> Result<Transcript, PipelineError> {
    transcribe_samples_with_cuts(samples, params, models, sink, &[])
}

/// Распознавание по готовому аудио с выключенными сценами (REQ-00021).
pub fn transcribe_samples_with_cuts(
    samples: &[f32],
    params: &AsrParams,
    models: &models::AsrModels,
    sink: Option<&crate::progress::ProgressSink>,
    cuts: &[(u64, u64)],
) -> Result<Transcript, PipelineError> {
    let chunks: Vec<vad::SpeechChunk> = vad::segments(samples, params, &models.vad)?
        .into_iter()
        .filter(|chunk| !in_cut(chunk, cuts))
        .collect();
    let texts = whisper::recognize_all(&chunks, params, models, sink)?;

    // Спикеры считаются всегда: REQ-00010 — диаризация обязательна.
    let speakers = if params.diarize {
        speaker::assign(&chunks, params, models)?
    } else {
        vec!["S1".to_string(); chunks.len()]
    };

    let terms = parse_terms(&params.initial_prompt);
    let mut utterances = Vec::new();
    for ((chunk, text), speaker) in chunks.iter().zip(texts.iter()).zip(speakers.iter()) {
        let text = trim_repetition(&apply_terms(text.trim(), &terms));
        if text.is_empty() {
            // Реплика без текста (шум, одиночный звук) в транскрипт не идёт.
            continue;
        }
        if is_hallucination(&text) {
            // Выдуманная фраза на тишине — в транскрипт не идёт (REQ-00006).
            continue;
        }
        let start = chunk.start as f64 / SAMPLE_RATE as f64;
        let end = (chunk.start + chunk.samples.len()) as f64 / SAMPLE_RATE as f64;
        utterances.push(Utterance {
            t_start: format_timecode(start),
            t_end: format_timecode(end),
            speaker: speaker.clone(),
            text,
        });
    }

    Ok(Transcript { utterances })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_decisions() {
        let p = AsrParams::default();
        assert_eq!(p.model, "large-v3-turbo");
        assert_eq!(p.language, "ru");
        assert_eq!(p.task, "transcribe");
        assert!(p.diarize, "диаризация обязательна в MVP");
        assert!(
            p.vad_min_silence_ms >= 600.0,
            "пауза 0,6 с разрывает реплику (REQ-00006)"
        );
    }

    #[test]
    fn terms_are_parsed_with_variants() {
        let terms = parse_terms("XLSX|xlsx|excel, CSV, конвертер");
        assert_eq!(terms.len(), 3);
        assert_eq!(terms[0].canonical, "XLSX");
        assert_eq!(terms[0].variants, vec!["xlsx", "excel"]);
        assert_eq!(terms[1].canonical, "CSV");
        assert!(terms[2].variants.is_empty());
    }

    #[test]
    fn acronym_is_normalised_to_canonical_case() {
        let terms = parse_terms("XLSX|excel, PicOS");
        let text = "выгружаем в xlsx и в excel, потом в picos";
        let out = apply_terms(text, &terms);
        assert_eq!(out, "выгружаем в XLSX и в XLSX, потом в PicOS");
    }

    #[test]
    fn lowercase_terms_keep_sentence_capital() {
        let terms = parse_terms("конвертер");
        let out = apply_terms("Конвертер xlsx", &terms);
        assert_eq!(out, "Конвертер xlsx");
    }

    #[test]
    fn text_without_terms_is_untouched() {
        let terms = parse_terms(DEFAULT_TERMS);
        let text = "Обычное предложение без терминов";
        assert_eq!(apply_terms(text, &terms), text);
    }

    #[test]
    fn degenerate_repetition_is_cut() {
        let text = "назвонке чтобы вы сделали с помощью этой программы \
                    назвонке чтобы вы сделали с помощью этой программы \
                    назвонке чтобы вы сделали с помощью этой программы";
        let out = trim_repetition(text);
        assert!(out.len() < text.len(), "повтор обрезан: {out}");
        assert!(out.contains("назвонке"));
        assert_eq!(
            out.matches("назвонке").count(),
            1,
            "осталась одна копия повтора: {out}"
        );
    }

    #[test]
    fn text_before_repetition_is_kept() {
        let text = "вступление и музыка \
                    назвонке чтобы вы сделали с помощью этой программы \
                    назвонке чтобы вы сделали с помощью этой программы";
        let out = trim_repetition(text);
        assert!(out.starts_with("вступление и музыка"), "{out}");
        assert_eq!(out.matches("назвонке").count(), 1, "{out}");
    }

    #[test]
    fn ordinary_text_keeps_whole() {
        let text = "да да я слышу вас да хорошо";
        assert_eq!(trim_repetition(text), text);
    }

    #[test]
    fn whisper_hallucination_is_recognised() {
        assert!(is_hallucination("Субтитры создавал DimaTorzok"));
        assert!(is_hallucination("субтитры создавал dimatorzok"));
        assert!(is_hallucination("Субтитры создавал D"), "обрезанная галлюцинация");
        assert!(is_hallucination("Thanks for watching!"));
        assert!(is_hallucination("спасибо за просмотр"));
        assert!(
            !is_hallucination("спасибо за просмотр демо ролика"),
            "живая речь не выбрасывается"
        );
        assert!(!is_hallucination("субтитры у нас в проекте"));
    }
}
