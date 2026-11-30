//! Препроцессинг кадра для OCR — REQ-00005.
//!
//! Требование: апскейл 2–3× (`lanczos`), перевод в grayscale и **мягкая**
//! бинаризация — субпиксельное сглаживание текста ломает жёсткий порог.
//! Поэтому в переходной зоне остаётся плавный градиент, а тёмные темы
//! инвертируются (светлый текст на тёмном фоне → тёмный текст на белом).
//!
//! Порог — **локальный адаптивный (Саувола)**, а не глобальный Оцу. Причина
//! измерена на эталонной записи: видео 548 kbps, штрихи букв размазаны
//! (33…232 при фоне 239…255), а глобальный Оцу по всему кадру даёт 126 и
//! разрывает штрихи — текст читается «пунктиром». Фиксированный порог
//! (190) читает светлый слайд, но выжигает тёмные кадры (фото, тёмная
//! тема) в белое пятно. Саувола держит и то и другое: порог считается по
//! локальному среднему и разбросу в окне.
//!
//! Ширина переходной зоны (`binarize_softness`) — крупная и **масштабируется
//! с апскейлом**: после `lanczos` 3× штрих размазан по многим уровням
//! яркости, и узкая зона (12) превращает его в «пунктир» — OCR читает
//! «Protection» как «Pictection». Замер на эталонной записи (кадр со слайдом
//! ONLYOFFICE, 13 контрольных подписей): зона 12 → 7 из 13, 48 → 10,
//! 64 → 12, 128 → 13 (13/13 — лучше, чем grayscale без бинаризации, 12/13).

use image::{GrayImage, Luma};

use crate::PipelineError;

use super::FrameParams;

/// Коэффициент Сауволы: меньше — чернила выделяются агрессивнее.
pub const SAUVOLA_K: f64 = 0.34;

/// Максимальное стандартное отклонение в формуле Сауволы (динамический
/// диапазон яркости, 8 бит).
pub const SAUVOLA_R: f64 = 128.0;

/// Радиус окна локальной статистики как доля меньшей стороны кадра.
pub const WINDOW_RATIO: f64 = 1.0 / 36.0;

/// Граница темы по медиане яркости: медиана темнее — тёмная тема.
pub const DARK_MEDIAN: u8 = 128;

/// Подготовить кадр к OCR: апскейл, grayscale, мягкая бинаризация, инверсия.
///
/// `raw` — grayscale-буфер кадра (`width * height` байт).
pub fn prepare(
    raw: &[u8],
    width: u32,
    height: u32,
    params: &FrameParams,
) -> Result<GrayImage, PipelineError> {
    let source = GrayImage::from_raw(width, height, raw.to_vec()).ok_or_else(|| {
        PipelineError::Invalid(format!(
            "кадр {width}×{height} не совпал с данными ({} байт)",
            raw.len()
        ))
    })?;

    // Тема определяется до апскейла: медиана по исходному кадру.
    let mut work = source;
    if params.invert_dark && is_dark_theme(&work) {
        invert(&mut work);
    }

    let mut image = upscale(&work, params.upscale);
    if params.binarize {
        // Карта порогов считается в разрешении исходного кадра: локальная
        // статистика — свойство сцены, а не её масштаба. Дальше карта
        // поднимается вместе с картинкой (линейная интерполяция — поля
        // гладкие), поэтому мягкая бинаризация остаётся по кадру.
        let radius = window_radius(width, height, params.binarize_radius);
        let map = sauvola_threshold_map(&work, radius, params.binarize_k);
        let map = upscale_map(&map, params.upscale);
        soft_binarize_map(&mut image, &map, params.binarize_softness);
    }
    Ok(image)
}

/// Апскейл в `factor` раз фильтром Lanczos3.
pub fn upscale(source: &GrayImage, factor: u32) -> GrayImage {
    if factor <= 1 {
        return source.clone();
    }
    let width = source.width() * factor;
    let height = source.height() * factor;
    image::imageops::resize(source, width, height, image::imageops::FilterType::Lanczos3)
}

/// Поднять карту порогов вместе с кадром (линейная интерполяция).
fn upscale_map(source: &GrayImage, factor: u32) -> GrayImage {
    if factor <= 1 {
        return source.clone();
    }
    image::imageops::resize(
        source,
        source.width() * factor,
        source.height() * factor,
        image::imageops::FilterType::Triangle,
    )
}

/// Радиус окна локальной статистики: заданный или от размера кадра.
pub fn window_radius(width: u32, height: u32, override_radius: u32) -> u32 {
    if override_radius > 0 {
        return override_radius;
    }
    let side = width.min(height) as f64;
    ((side * WINDOW_RATIO).round() as u32).max(4)
}

/// Карта локальных порогов по Сауволе.
///
/// Порог в точке: `m * (1 + k * (s/R - 1))`, где `m` — локальное среднее,
/// `s` — локальное стандартное отклонение, `R` — 128. Считается через
/// интегральные изображения: сумма и сумма квадратов, O(1) на пиксель.
pub fn sauvola_threshold_map(image: &GrayImage, radius: u32, k: f64) -> GrayImage {
    let width = image.width() as usize;
    let height = image.height() as usize;
    if width == 0 || height == 0 {
        return GrayImage::new(image.width(), image.height());
    }
    let (sum, sum_sq) = integral_images(image);
    let mut out = GrayImage::new(image.width(), image.height());
    let r = radius as i64;

    for y in 0..height {
        let y0 = (y as i64 - r).max(0) as usize;
        let y1 = ((y as i64 + r) as usize).min(height - 1);
        for x in 0..width {
            let x0 = (x as i64 - r).max(0) as usize;
            let x1 = ((x as i64 + r) as usize).min(width - 1);
            let area = ((x1 - x0 + 1) * (y1 - y0 + 1)) as f64;
            let mean = rect_sum(&sum, width, x0, y0, x1, y1) as f64 / area;
            let mean_sq = rect_sum(&sum_sq, width, x0, y0, x1, y1) as f64 / area;
            let deviation = (mean_sq - mean * mean).max(0.0).sqrt();
            let threshold = mean * (1.0 + k * (deviation / SAUVOLA_R - 1.0));
            out.put_pixel(
                x as u32,
                y as u32,
                Luma([threshold.round().clamp(0.0, 255.0) as u8]),
            );
        }
    }
    out
}

/// Интегральные изображения: суммы и суммы квадратов яркости.
fn integral_images(image: &GrayImage) -> (Vec<u64>, Vec<u64>) {
    let width = image.width() as usize;
    let height = image.height() as usize;
    let stride = width + 1;
    let mut sum = vec![0u64; stride * (height + 1)];
    let mut sum_sq = vec![0u64; stride * (height + 1)];

    for y in 0..height {
        let mut row_sum = 0u64;
        let mut row_sum_sq = 0u64;
        let current = (y + 1) * stride;
        let previous = y * stride;
        for x in 0..width {
            let value = image.get_pixel(x as u32, y as u32).0[0] as u64;
            row_sum += value;
            row_sum_sq += value * value;
            sum[current + x + 1] = sum[previous + x + 1] + row_sum;
            sum_sq[current + x + 1] = sum_sq[previous + x + 1] + row_sum_sq;
        }
    }
    (sum, sum_sq)
}

/// Сумма по прямоугольнику (включительно) в интегральном изображении.
///
/// Вычитания идут в порядке, где оба промежуточных результата неотрицательны
/// (в отличие от классической формулы включений-исключений, где промежуточная
/// разность может уйти в минус).
fn rect_sum(integral: &[u64], width: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> u64 {
    let stride = width + 1;
    let bottom = (y1 + 1) * stride;
    let top = y0 * stride;
    (integral[bottom + (x1 + 1)] - integral[bottom + x0])
        - (integral[top + (x1 + 1)] - integral[top + x0])
}

/// Тёмная ли тема: фон тёмный, текст светлый.
///
/// По медиане яркости кадра: медиана темнее половины диапазона — тема
/// тёмная. Медиана, а не доля ярких пикселей: правая колонка участников и
/// верхняя полоса кадра чёрные и не должны определять тему.
pub fn is_dark_theme(image: &GrayImage) -> bool {
    median(image) < DARK_MEDIAN
}

/// Медиана яркости кадра.
fn median(image: &GrayImage) -> u8 {
    let mut histogram = [0u64; 256];
    let mut total = 0u64;
    for pixel in image.pixels() {
        histogram[pixel.0[0] as usize] += 1;
        total += 1;
    }
    if total == 0 {
        return 0;
    }
    let half = total / 2;
    let mut accumulated = 0u64;
    for (level, count) in histogram.iter().enumerate() {
        accumulated += count;
        if accumulated > half {
            return level as u8;
        }
    }
    255
}

/// Инверсия яркости.
pub fn invert(image: &mut GrayImage) {
    for pixel in image.pixels_mut() {
        pixel.0[0] = 255 - pixel.0[0];
    }
}

/// Мягкая бинаризация с локальным порогом: плавный переход шириной
/// `softness` вокруг порога каждого пикселя.
///
/// Переход сглажен функцией smoothstep — так сохраняется субпиксельная
/// информация о границах букв, которую жёсткий порог уничтожает.
pub fn soft_binarize_map(image: &mut GrayImage, thresholds: &GrayImage, softness: u8) {
    let width = image.width() as usize;
    let height = image.height() as usize;
    let center = thresholds.width() as usize;
    let width = width.min(center);
    let height = height.min(thresholds.height() as usize);
    let band = softness.max(1) as f32;

    for y in 0..height {
        for x in 0..width {
            let threshold = thresholds.get_pixel(x as u32, y as u32).0[0] as f32;
            let value = image.get_pixel(x as u32, y as u32).0[0] as f32;
            let t = ((value - (threshold - band)) / (2.0 * band)).clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            image.put_pixel(x as u32, y as u32, Luma([(smooth * 255.0).round() as u8]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Кадр: белый фон, чёрный текст в левом верхнем углу.
    fn text_frame(width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![255u8; (width * height) as usize];
        for y in 0..(height / 4) {
            for x in 0..(width / 4) {
                data[(y * width + x) as usize] = 0;
            }
        }
        data
    }

    #[test]
    fn sauvola_map_separates_ink_from_background() {
        let image = GrayImage::from_raw(40, 40, text_frame(40, 40)).unwrap();
        let map = sauvola_threshold_map(&image, 8, SAUVOLA_K);
        // Внутри текста порог ниже, чем на чистом фоне.
        let ink = map.get_pixel(5, 5).0[0];
        let background = map.get_pixel(35, 35).0[0];
        assert!(
            ink < background,
            "порог в тексте должен быть ниже: {ink} против {background}"
        );
        assert!(background > 128, "фон должен остаться светлым: {background}");
    }

    #[test]
    fn sauvola_map_keeps_text_readable_on_uniform_background() {
        // Серая «дымка» на белом фоне (след сжатия видео): глобальный
        // порог здесь разорвал бы штрих, локальный — нет.
        let mut data = vec![240u8; 60 * 60];
        for y in 20..30 {
            for x in 20..25 {
                data[y * 60 + x] = 90;
            }
        }
        let image = GrayImage::from_raw(60, 60, data).unwrap();
        let map = sauvola_threshold_map(&image, 10, SAUVOLA_K);
        let mut binarized = image.clone();
        soft_binarize_map(&mut binarized, &map, 12);
        assert!(
            binarized.get_pixel(22, 25).0[0] < 64,
            "штрих должен остаться тёмным: {}",
            binarized.get_pixel(22, 25).0[0]
        );
        assert!(
            binarized.get_pixel(50, 50).0[0] > 223,
            "фон должен остаться светлым: {}",
            binarized.get_pixel(50, 50).0[0]
        );
    }

    #[test]
    fn light_theme_is_not_inverted() {
        let image = GrayImage::from_raw(40, 40, text_frame(40, 40)).unwrap();
        assert!(!is_dark_theme(&image));
    }

    #[test]
    fn dark_theme_is_detected() {
        let mut data = text_frame(40, 40);
        for value in data.iter_mut() {
            *value = 255 - *value;
        }
        let image = GrayImage::from_raw(40, 40, data).unwrap();
        assert!(is_dark_theme(&image));
    }

    #[test]
    fn black_column_does_not_make_theme_dark() {
        // Правая треть кадра чёрная (колонка участников), остальное — светлый
        // слайд. Тема должна остаться светлой.
        let mut data = vec![255u8; 60 * 40];
        for y in 0..40 {
            for x in 40..60 {
                data[y * 60 + x] = 0;
            }
        }
        let image = GrayImage::from_raw(60, 40, data).unwrap();
        assert!(!is_dark_theme(&image));
    }

    #[test]
    fn soft_binarize_map_keeps_gradient_at_edges() {
        let mut data = vec![0u8; 9];
        data[4] = 128; // значение на границе порога
        let mut image = GrayImage::from_raw(3, 3, data).unwrap();
        let map = GrayImage::from_pixel(3, 3, Luma([128]));
        soft_binarize_map(&mut image, &map, 20);
        let center = image.get_pixel(1, 1).0[0];
        assert!(
            (60..=195).contains(&center),
            "на границе порога должно остаться промежуточное значение: {center}"
        );
        assert_eq!(image.get_pixel(0, 0).0[0], 0);
    }

    #[test]
    fn wide_transition_keeps_stroke_intensity() {
        // Широкий переход (128) сохраняет полутона штриха, узкий (12) —
        // превращает в «пунктир»: на эталонной записи из-за этого OCR
        // читал «Protection» как «Pictection».
        let mut data = vec![200u8; 3];
        data[1] = 90; // штрих в полутоне
        let image = GrayImage::from_raw(3, 1, data).unwrap();
        let map = GrayImage::from_pixel(3, 1, Luma([150]));

        let mut wide = image.clone();
        soft_binarize_map(&mut wide, &map, 128);
        let mut narrow = image.clone();
        soft_binarize_map(&mut narrow, &map, 12);

        assert!(
            wide.get_pixel(1, 0).0[0] > narrow.get_pixel(1, 0).0[0],
            "широкий переход должен сохранить больше полутонов: {} против {}",
            wide.get_pixel(1, 0).0[0],
            narrow.get_pixel(1, 0).0[0]
        );
        assert!(
            wide.get_pixel(1, 0).0[0] > 40,
            "штрих не должен выродиться в точку: {}",
            wide.get_pixel(1, 0).0[0]
        );
    }

    #[test]
    fn prepare_upscales_and_keeps_size() {
        let params = FrameParams {
            upscale: 2,
            binarize: false,
            invert_dark: false,
            ..FrameParams::default()
        };
        let image = prepare(&text_frame(20, 10), 20, 10, &params).unwrap();
        assert_eq!(image.width(), 40);
        assert_eq!(image.height(), 20);
    }

    #[test]
    fn prepare_inverts_dark_theme() {
        let mut data = text_frame(20, 10);
        for value in data.iter_mut() {
            *value = 255 - *value;
        }
        let params = FrameParams {
            upscale: 1,
            binarize: false,
            invert_dark: true,
            ..FrameParams::default()
        };
        let image = prepare(&data, 20, 10, &params).unwrap();
        // После инверсии фон снова светлый.
        assert!(image.get_pixel(18, 8).0[0] > 200);
    }

    #[test]
    fn prepare_rejects_mismatched_buffer() {
        let params = FrameParams::default();
        let err = prepare(&[0u8; 10], 20, 10, &params).expect_err("размер не совпал");
        assert!(err.to_string().contains("20×10"));
    }

    #[test]
    fn window_radius_follows_frame_size() {
        assert_eq!(window_radius(1920, 1080, 0), 30);
        assert_eq!(window_radius(1920, 1080, 12), 12);
    }
}
