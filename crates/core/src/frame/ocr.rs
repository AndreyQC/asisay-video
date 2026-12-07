//! OCR кадра сцены на локальных моделях — REQ-00005.
//!
//! Движок — `paddleocr_rs_onnx`: только ONNX-модели, без внешних DLL и без
//! сетевых вызовов (пайплайн полностью офлайн, REQ-00011). Модели лежат
//! локально, пути — в конфигурации (`ASISAY_OCR_MODELS` или каталог
//! `models/ocr` рядом с репозиторием).
//!
//! Русский язык обеспечивается моделью распознавания
//! `cyrillic_PP-OCRv5_mobile_rec` и её словарём: в китайских моделях
//! (`ch_*`) кириллицы нет, русский текст ими не читается.
//!
//! Модели:
//!
//! | файл | назначение |
//! |---|---|
//! | `ppocrv5_mobile_det.onnx` | детекция текстовых блоков (DBNet) |
//! | `ppocrv5_cyrillic_rec.onnx` | распознавание текста (CTC) |
//! | `ppocrv5_cyrillic_dict.txt` | словарь символов |
//!
//! Распознавание идёт **по кропам**, а не через `recognize_all`: движок в
//! `recognize_text` переводит весь кадр в RGB для каждого региона, а кадр
//! после апскейла 3× — это 5760×3240. На эталонной записи это 10,9 с на
//! кадр против 4,0 с по кропам при том же результате.

use std::path::{Path, PathBuf};

use paddleocr_rs_onnx::{OcrEngine, TextRegion};

use crate::PipelineError;

/// Блок текста с геометрией — тип артефакта, живёт в формате, чтобы его
/// можно было положить в запись сцены (REQ-00015).
pub use asisay_video_format::TextBlock;

/// Каталог моделей по умолчанию: `models/ocr` в корне репозитория.
pub const DEFAULT_MODELS_DIR: &str = "models/ocr";

/// Переменная окружения с путём к каталогу моделей.
pub const MODELS_DIR_ENV: &str = "ASISAY_OCR_MODELS";

/// Имя файла модели детекции.
pub const DET_MODEL: &str = "ppocrv5_mobile_det.onnx";

/// Имя файла модели распознавания (кириллица).
pub const REC_MODEL: &str = "ppocrv5_cyrillic_rec.onnx";

/// Имя файла словаря.
pub const DICT_FILE: &str = "ppocrv5_cyrillic_dict.txt";

/// Порог уверенности распознавания: ниже — мусор (одиночные цифры и
/// обрывки из мелких элементов интерфейса).
///
/// Отсортировано по эталонной записи: реальные подписи слайда распознаются
/// с уверенностью 0,7…1,0, а шум из иконок и аватаров — 0,14…0,41.
pub const MIN_CONFIDENCE: f32 = 0.5;

/// Движок OCR: модель детекции, модель распознавания и словарь.
#[derive(Debug)]
pub struct OcrModels {
    pub det: Vec<u8>,
    pub rec: Vec<u8>,
    pub keys: Vec<u8>,
}

impl OcrModels {
    /// Загрузить модели из каталога `dir`.
    pub fn load(dir: &Path) -> Result<Self, PipelineError> {
        let det = read_model(&dir.join(DET_MODEL))?;
        let rec = read_model(&dir.join(REC_MODEL))?;
        let mut keys = read_model(&dir.join(DICT_FILE))?;
        // В словаре PaddleOCR пробела нет: он добавляется последним
        // символом набора. Без него декодер отбрасывает класс пробела, и
        // слова слипаются («Отметитькактаблицу»). Пробел дописывается
        // при загрузке — файл модели не правится.
        if !keys.ends_with(b" \n") {
            keys.extend_from_slice(b" \n");
        }
        Ok(Self { det, rec, keys })
    }

    /// Поднять движок распознавания.
    pub fn engine(&self) -> Result<OcrEngine, PipelineError> {
        OcrEngine::new(&self.det, &self.rec, &self.keys)
            .map_err(|e| PipelineError::Invalid(format!("OCR-движок не поднялся: {e}")))
    }
}

/// Прочитать файл модели.
fn read_model(path: &Path) -> Result<Vec<u8>, PipelineError> {
    std::fs::read(path).map_err(|e| {
        PipelineError::Invalid(format!(
            "не удалось прочитать модель {}: {e}",
            path.display()
        ))
    })
}

/// Каталог моделей: переменная окружения → каталог по умолчанию.
pub fn models_dir() -> PathBuf {
    match std::env::var_os(MODELS_DIR_ENV) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(DEFAULT_MODELS_DIR),
    }
}

/// Проверить, что модели на месте — с понятным сообщением о том, что скачать.
pub fn ensure_models(dir: &Path) -> Result<OcrModels, PipelineError> {
    OcrModels::load(dir).map_err(|e| {
        PipelineError::Invalid(format!(
            "{e}\n  \
             Ожидаются файлы: {DET_MODEL}, {REC_MODEL}, {DICT_FILE}\n  \
             Каталог задаётся переменной {MODELS_DIR_ENV} (по умолчанию {DEFAULT_MODELS_DIR})"
        ))
    })
}

/// Распознать текст на кадре: детекция блоков и чтение каждого по кропу.
///
/// Результат отсортирован сверху вниз, слева направо — как читается слайд.
pub fn recognize(engine: &OcrEngine, frame: &Path) -> Result<Vec<TextBlock>, PipelineError> {
    let image = image::open(frame)
        .map_err(|e| PipelineError::Io(format!("чтение кадра {}: {e}", frame.display())))?;
    recognize_image(engine, &image, MIN_CONFIDENCE)
}

/// Распознать текст на готовом изображении — детекция блоков и чтение каждого
/// по кропу.
///
/// Отдельная функция для выделенного фрагмента кадра (REQ-00015): там
/// изображение уже вырезано, а не лежит в файле. Порог `min_confidence`
/// задаётся вызывающим: для фрагмента он ниже, чтобы слабый текст не
/// отбрасывался молча, а попадал в оценку уверенности и решал, звать ли
/// модель.
pub fn recognize_image(
    engine: &OcrEngine,
    image: &image::DynamicImage,
    min_confidence: f32,
) -> Result<Vec<TextBlock>, PipelineError> {
    let regions = engine
        .detect_text_regions(image)
        .map_err(|e| PipelineError::Invalid(format!("детекция текста не отработала: {e}")))?;

    let mut blocks = Vec::with_capacity(regions.len());
    for region in &regions {
        let Some(crop) = crop_of(image, region) else {
            continue;
        };
        let local = TextRegion {
            bbox: region.bbox.map(|p| [p[0] - crop.origin_x, p[1] - crop.origin_y]),
            confidence: region.confidence,
        };
        let Ok(decoded) = engine.recognize_text(&crop.image, &local) else {
            continue;
        };
        let text = decoded.text.trim();
        if text.is_empty() || decoded.score < min_confidence {
            continue;
        }
        blocks.push(TextBlock {
            text: text.to_string(),
            confidence: decoded.score,
            x: min_x(region),
            y: min_y(region),
            width: max_x(region) - min_x(region),
            height: max_y(region) - min_y(region),
        });
    }

    blocks.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    Ok(blocks)
}

/// Кроп кадра по региону и его смещение в исходном кадре.
struct Crop {
    image: image::DynamicImage,
    origin_x: f32,
    origin_y: f32,
}

/// Вырезать регион из кадра.
fn crop_of(image: &image::DynamicImage, region: &TextRegion) -> Option<Crop> {
    let x0 = min_x(region).floor().max(0.0) as u32;
    let y0 = min_y(region).floor().max(0.0) as u32;
    let x1 = (max_x(region).ceil() as u32).min(image.width());
    let y1 = (max_y(region).ceil() as u32).min(image.height());
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(Crop {
        image: image.crop_imm(x0, y0, x1 - x0, y1 - y0),
        origin_x: x0 as f32,
        origin_y: y0 as f32,
    })
}

/// Левая граница региона в координатах кадра.
fn min_x(region: &TextRegion) -> f32 {
    region.bbox.iter().map(|p| p[0]).fold(f32::MAX, f32::min)
}

/// Правая граница региона в координатах кадра.
fn max_x(region: &TextRegion) -> f32 {
    region.bbox.iter().map(|p| p[0]).fold(f32::MIN, f32::max)
}

/// Верхняя граница региона в координатах кадра.
fn min_y(region: &TextRegion) -> f32 {
    region.bbox.iter().map(|p| p[1]).fold(f32::MAX, f32::min)
}

/// Нижняя граница региона в координатах кадра.
fn max_y(region: &TextRegion) -> f32 {
    region.bbox.iter().map(|p| p[1]).fold(f32::MIN, f32::max)
}

/// Склеить блоки в текст для записи в `scenes.jsonl`.
///
/// Блоки одной строки (перекрытие по вертикали) склеиваются через пробел —
/// так «Создать» и «Быстрая» не превращаются в «СоздатьБыстрая».
pub fn blocks_to_text(blocks: &[TextBlock]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut current: Vec<&TextBlock> = Vec::new();

    for block in blocks {
        let same_line = current
            .first()
            .map(|first| {
                let overlap = (first.y + first.height).min(block.y + block.height)
                    - first.y.max(block.y);
                overlap > 0.5 * first.height.min(block.height).max(1.0)
            })
            .unwrap_or(false);
        if same_line {
            current.push(block);
        } else {
            lines.push(join_line(&current));
            current = vec![block];
        }
    }
    if !current.is_empty() {
        lines.push(join_line(&current));
    }
    lines
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Склеить блоки одной строки через пробел, в порядке слева направо.
fn join_line(blocks: &[&TextBlock]) -> String {
    let mut sorted: Vec<&&TextBlock> = blocks.iter().collect();
    sorted.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    sorted
        .iter()
        .map(|block| block.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(text: &str, x: f32, y: f32, width: f32, height: f32) -> TextBlock {
        TextBlock {
            text: text.to_string(),
            confidence: 0.9,
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn missing_models_report_what_to_download() {
        let err = ensure_models(Path::new("нет-такого-каталога")).expect_err("моделей нет");
        let message = err.to_string();
        assert!(message.contains(DET_MODEL));
        assert!(message.contains(REC_MODEL));
        assert!(message.contains(DICT_FILE));
        assert!(message.contains(MODELS_DIR_ENV));
    }

    #[test]
    fn models_dir_follows_environment() {
        let previous = std::env::var_os(MODELS_DIR_ENV);
        std::env::set_var(MODELS_DIR_ENV, r"C:\модели\ocr");
        assert_eq!(models_dir(), PathBuf::from(r"C:\модели\ocr"));
        match previous {
            Some(value) => std::env::set_var(MODELS_DIR_ENV, value),
            None => std::env::remove_var(MODELS_DIR_ENV),
        }
    }

    #[test]
    fn blocks_in_one_line_are_joined_with_space() {
        let blocks = vec![
            block("Отметить", 10.0, 100.0, 80.0, 20.0),
            block("как", 100.0, 101.0, 30.0, 19.0),
            block("таблицу", 140.0, 99.0, 70.0, 21.0),
        ];
        assert_eq!(blocks_to_text(&blocks), "Отметить как таблицу");
    }

    #[test]
    fn blocks_on_different_lines_stay_separate() {
        let blocks = vec![
            block("Заголовок", 10.0, 10.0, 100.0, 20.0),
            block("Тело", 10.0, 60.0, 100.0, 20.0),
        ];
        assert_eq!(blocks_to_text(&blocks), "Заголовок\nТело");
    }

    #[test]
    fn empty_blocks_are_skipped() {
        let blocks = vec![
            block("   ", 10.0, 10.0, 10.0, 10.0),
            block("Текст", 0.0, 0.0, 10.0, 10.0),
        ];
        assert_eq!(blocks_to_text(&blocks), "Текст");
    }
}
