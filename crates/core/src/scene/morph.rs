//! Морфология маски различия и признаки прокрутки — REQ-00004.
//!
//! Пороги из разбора прототипа §4.5:
//!
//! - порог яркости разности — 25 (выше шума сжатия);
//! - эрозия ядром 3×3 (съедает курсор и подсветки);
//! - крупная компонента — > 650 px (0,5 % кадра уменьшенного размера);
//! - порог новой сцены — > 1,5 % кадра.
//!
//! Прокрутка документа (разбор §4.6) меняет кадр целиком, но сцена та же:
//! отличие объясняется вертикальным сдвигом содержимого. Признак
//! прокрутки — совпадение содержимого при ненулевом сдвиге.
//!
//! Знак сдвига: `dy > 0` — содержимое ушло вниз, то есть строка `y`
//! текущего кадра соответствует строке `y - dy` опорного.

/// Порог яркости разности: выше шума сжатия.
pub const BRIGHTNESS_DIFF_THRESHOLD: u8 = 25;

/// Порог площади компоненты, ниже которой компонента считается мелкой
/// (курсор, подсветка) и в метрику не входит.
pub const MIN_COMPONENT_PX: u64 = 650;

/// Бинарная маска различия: 1 — пиксель изменился.
pub type Mask = Vec<u8>;

/// Порог площади крупных компонент, при котором кадр считается новой сценой.
///
/// Метрика — сумма площадей компонент крупнее `MIN_COMPONENT_PX`; порог
/// задаётся как доля кадра.
pub fn scene_threshold_px(scene_threshold: f64, frame_area: usize) -> u64 {
    (scene_threshold * frame_area as f64).ceil() as u64
}

/// Маска различия: `|cur - ref| > threshold`, вне исключённого ROI.
///
/// `roi` — прямоугольник в пикселях кадра (x0, y0, x1, y1), пиксели в нём
/// не считаются изменившимися (ROI веб-камеры).
pub fn diff_mask(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    roi: Option<(usize, usize, usize, usize)>,
    mask: &mut Mask,
) -> u64 {
    mask.clear();
    mask.resize(cur.len(), 0);

    let mut changed = 0u64;
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let i = row + x;
            let d = cur[i].abs_diff(reference[i]);
            if d > threshold {
                mask[i] = 1;
                changed += 1;
            }
        }
    }

    if let Some((x0, y0, x1, y1)) = roi {
        for y in y0..y1.min(height) {
            let row = y * width;
            for x in x0..x1.min(width) {
                let i = row + x;
                if mask[i] == 1 {
                    mask[i] = 0;
                    changed -= 1;
                }
            }
        }
    }

    changed
}

/// Бинарная эрозия ядром 3×3 (separable: горизонталь, затем вертикаль).
///
/// Пиксели за границей кадра считаются «не изменёнными», поэтому края
/// маски подъедаются на пиксель — это соответствует erode с нулевым
/// дополнением.
pub fn erode_3x3(mask: &Mask, width: usize, height: usize, tmp: &mut Mask, out: &mut Mask) {
    tmp.clear();
    tmp.resize(mask.len(), 0);
    out.clear();
    out.resize(mask.len(), 0);

    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let i = row + x;
            let left = if x > 0 { mask[i - 1] } else { 0 };
            let right = if x + 1 < width { mask[i + 1] } else { 0 };
            tmp[i] = left & mask[i] & right;
        }
    }

    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let i = row + x;
            let up = if y > 0 { tmp[i - width] } else { 0 };
            let down = if y + 1 < height { tmp[i + width] } else { 0 };
            out[i] = up & tmp[i] & down;
        }
    }
}

/// Сумма площадей связных компонент крупнее `min_component_px`.
///
/// Связность — 8-связная (диагонали считаются продолжением компоненты).
/// Метрика не зависит от числа пикселей: камера даёт много мелких
/// компонент, смена слайда — крупные.
pub fn large_component_area(
    mask: &Mask,
    width: usize,
    height: usize,
    min_component_px: u64,
    labels: &mut Vec<i32>,
    stack: &mut Vec<usize>,
) -> u64 {
    labels.clear();
    labels.resize(mask.len(), -1);

    let mut area = 0u64;
    let mut label = 0i32;

    for start in 0..mask.len() {
        if mask[start] == 0 || labels[start] != -1 {
            continue;
        }
        label += 1;
        let mut size = 0u64;
        stack.clear();
        stack.push(start);
        labels[start] = label;

        while let Some(i) = stack.pop() {
            size += 1;
            let x = i % width;
            let y = i / width;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= width as i32 || ny >= height as i32 {
                        continue;
                    }
                    let j = ny as usize * width + nx as usize;
                    if mask[j] == 1 && labels[j] == -1 {
                        labels[j] = label;
                        stack.push(j);
                    }
                }
            }
        }

        if size > min_component_px {
            area += size;
        }
    }

    area
}

/// Профиль строки: средняя яркость по сегментам.
///
/// Нужен для оценки вертикального сдвига: при прокрутке профили строк
/// совпадают со сдвигом. Пиксели ROI (колонка участников) в профиль не
/// входят — иначе «неподвижная» колонка смазывала бы сдвиг.
pub fn row_profile(
    frame: &[u8],
    width: usize,
    height: usize,
    buckets: usize,
    roi: Option<(usize, usize, usize, usize)>,
) -> Vec<u8> {
    let mut profile = vec![0u8; height * buckets];
    let seg = width.div_ceil(buckets);
    for y in 0..height {
        for b in 0..buckets {
            let x0 = b * seg;
            let x1 = ((b + 1) * seg).min(width);
            let mut sum = 0u32;
            let mut count = 0u32;
            for x in x0..x1 {
                if let Some((rx0, ry0, rx1, ry1)) = roi {
                    if x >= rx0 && x < rx1 && y >= ry0 && y < ry1 {
                        continue;
                    }
                }
                sum += frame[y * width + x] as u32;
                count += 1;
            }
            profile[y * buckets + b] = if count == 0 {
                0
            } else {
                (sum / count) as u8
            };
        }
    }
    profile
}

/// Оценка вертикального сдвига `dy` по профилям строк.
///
/// `dy > 0` — содержимое сдвинулось вниз: строка `y` текущего кадра
/// соответствует строке `y - dy` опорного. Возвращает среднюю разницу
/// профилей в единицах яркости.
pub fn profile_shift_cost(
    cur: &[u8],
    reference: &[u8],
    height: usize,
    buckets: usize,
    dy: i32,
) -> f64 {
    let mut sum = 0f64;
    let mut count = 0u64;
    let y_start = dy.max(0) as usize;
    let y_end = (height as i32 + dy).min(height as i32).max(0) as usize;
    for y in y_start..y_end {
        let cur_row = y * buckets;
        let ref_row = (y as i32 - dy) as usize * buckets;
        for b in 0..buckets {
            sum += cur[cur_row + b].abs_diff(reference[ref_row + b]) as f64;
            count += 1;
        }
    }
    if count == 0 {
        return f64::MAX;
    }
    sum / count as f64
}

/// Лучший вертикальный сдвиг по профилям строк.
///
/// Ищется в диапазоне `±max_shift`, при этом `|dy| < min_shift` не
/// рассматривается: нулевой сдвиг — это «кадр не двигался», а не
/// признак прокрутки. Возвращает сдвиг и среднюю разницу профилей.
pub fn best_profile_shift(
    cur: &[u8],
    reference: &[u8],
    height: usize,
    buckets: usize,
    min_shift: usize,
    max_shift: usize,
) -> (i32, f64) {
    let mut best = (0i32, f64::MAX);
    for dy in -(max_shift as i32)..=(max_shift as i32) {
        if dy.unsigned_abs() < min_shift as u32 {
            continue;
        }
        let cost = profile_shift_cost(cur, reference, height, buckets, dy);
        if cost < best.1 {
            best = (dy, cost);
        }
    }
    best
}

/// Маска различия кадров, сдвинутых по вертикали на `dy` строк.
///
/// Сравниваются только перекрывающиеся строки: у краёв нет соответствия,
/// и их содержимое при прокрутке закономерно другое.
pub fn diff_mask_shifted(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    dy: i32,
    roi: Option<(usize, usize, usize, usize)>,
    mask: &mut Mask,
) -> (u64, u64) {
    mask.clear();
    mask.resize(cur.len(), 0);

    let y_start = dy.max(0) as usize;
    let y_end = (height as i32 + dy).min(height as i32).max(0) as usize;

    let mut changed = 0u64;
    let mut compared = 0u64;
    for y in y_start..y_end {
        let row = y * width;
        let ref_row = (y as i32 - dy) as usize * width;
        for x in 0..width {
            let i = row + x;
            if let Some((rx0, ry0, rx1, ry1)) = roi {
                if x >= rx0 && x < rx1 && y >= ry0 && y < ry1 {
                    continue;
                }
            }
            compared += 1;
            if cur[i].abs_diff(reference[ref_row + x]) > threshold {
                mask[i] = 1;
                changed += 1;
            }
        }
    }

    (changed, compared)
}

/// Совпадение двух кадров при вертикальном сдвиге.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShiftMatch {
    /// Найденный сдвиг, строки (положительный — содержимое ушло вниз).
    pub dy: i32,
    /// Доля различающихся пикселей в перекрытии при этом сдвиге.
    pub ratio: f64,
    /// Число строк в перекрытии.
    pub overlap_rows: usize,
}

/// Ось сдвига содержимого.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShiftAxis {
    /// Сдвиг по вертикали (строки): прокрутка страницы вверх/вниз.
    Vertical,
    /// Сдвиг по горизонтали (колонки): прокрутка широкой таблицы вбок.
    Horizontal,
}

/// Параметры поиска прокрутки (разбор §4.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollParams {
    /// Максимальный сдвиг по вертикали (строки уменьшенного кадра).
    pub max_shift_y: usize,
    /// Максимальный сдвиг по горизонтали (колонки уменьшенного кадра).
    pub max_shift_x: usize,
    /// Число сегментов в профиле строк — грубый поиск сдвига.
    pub buckets: usize,
    /// Минимальный сдвиг, при котором изменение считается прокруткой.
    pub min_shift: usize,
    /// Минимальное число сравненных пикселей в перекрытии: отсекает
    /// вырожденные совпадения на узком краю кадра.
    pub min_overlap_samples: usize,
    /// Минимальный размер перекрытия вдоль оси (строки или колонки).
    pub min_overlap: usize,
    /// Доля различающихся пикселей при сдвиге, при которой содержимое
    /// считается совпавшим.
    pub match_ratio: f64,
    /// Минимальная доля различия без сдвига: ниже этого изменения
    /// незначимы и прокруткой быть не могут.
    pub base_ratio: f64,
    /// Минимальное относительное падение доли различия при сдвиге.
    pub drop_ratio: f64,
    /// Минимальная доля изменившихся пикселей, которая должна попасть в
    /// перекрытие при найденном сдвиге.
    pub coverage: f64,
}

impl Default for ScrollParams {
    fn default() -> Self {
        Self {
            max_shift_y: 120,
            max_shift_x: 200,
            buckets: 8,
            min_shift: 2,
            min_overlap_samples: 4000,
            min_overlap: 40,
            match_ratio: 0.02,
            base_ratio: 0.03,
            drop_ratio: 0.9,
            coverage: 0.5,
        }
    }
}

/// Доля различающихся пикселей при сдвиге `dy` и число строк перекрытия.
///
/// `None`, если перекрытия нет или в нём слишком мало сравнённых пикселей.
pub fn shift_ratio(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    roi: Option<(usize, usize, usize, usize)>,
    dy: i32,
    min_samples: usize,
) -> Option<(f64, usize)> {
    let (changed, compared, overlap_rows) =
        shift_diff(cur, reference, threshold, width, height, roi, dy);
    if compared == 0 || compared < min_samples as u64 {
        return None;
    }
    Some((changed as f64 / compared as f64, overlap_rows))
}

/// Лучший вертикальный сдвиг, при котором кадры совпадают.
///
/// Признак прокрутки: содержимое кадра сдвинуто целиком, поэтому в
/// перекрытии разницы почти нет. Смена слайда такого сдвига не имеет — в
/// перекрытии остаётся разница.
///
/// Сравниваются только перекрывающиеся строки: за краями соответствия
/// нет, и там содержимое при прокрутке закономерно другое.
pub fn best_shift(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    roi: Option<(usize, usize, usize, usize)>,
    max_shift: usize,
    min_samples: usize,
) -> ShiftMatch {
    let mut best = ShiftMatch {
        dy: 0,
        ratio: f64::MAX,
        overlap_rows: 0,
    };

    for dy in -(max_shift as i32)..=(max_shift as i32) {
        let Some((ratio, overlap_rows)) =
            shift_ratio(cur, reference, threshold, width, height, roi, dy, min_samples)
        else {
            continue;
        };
        // При равной доле разницы предпочитаем меньший сдвиг: он объясняет
        // изменение наименьшим вмешательством.
        let better = ratio < best.ratio - 1e-9
            || ((ratio - best.ratio).abs() <= 1e-9
                && dy.unsigned_abs() < best.dy.unsigned_abs());
        if better {
            best = ShiftMatch {
                dy,
                ratio,
                overlap_rows,
            };
        }
    }

    best
}

/// Лучший сдвиг в окрестности `dy0` (±`radius`).
///
/// Уточнение грубого поиска по профилю строк: профиль даёт кандидата с
/// точностью до нескольких строк, а решение принимается по пикселям.
pub fn best_shift_near(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    roi: Option<(usize, usize, usize, usize)>,
    dy0: i32,
    radius: usize,
    min_samples: usize,
) -> ShiftMatch {
    let mut best = ShiftMatch {
        dy: dy0,
        ratio: f64::MAX,
        overlap_rows: 0,
    };

    for dy in (dy0 - radius as i32)..=(dy0 + radius as i32) {
        let Some((ratio, overlap_rows)) =
            shift_ratio(cur, reference, threshold, width, height, roi, dy, min_samples)
        else {
            continue;
        };
        let better = ratio < best.ratio - 1e-9
            || ((ratio - best.ratio).abs() <= 1e-9
                && dy.unsigned_abs() < best.dy.unsigned_abs());
        if better {
            best = ShiftMatch {
                dy,
                ratio,
                overlap_rows,
            };
        }
    }

    best
}

/// Итог проверки «изменение — это прокрутка».
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollMatch {
    /// Ось, вдоль которой искали сдвиг.
    pub axis: ShiftAxis,
    /// Сдвиг по вертикали (строки); 0 для горизонтальной оси.
    pub dy: i32,
    /// Сдвиг по горизонтали (колонки); 0 для вертикальной оси.
    pub dx: i32,
    /// Доля различающихся пикселей без сдвига.
    pub base_ratio: f64,
    /// Доля различающихся пикселей при найденном сдвиге.
    pub best_ratio: f64,
    /// Число строк в перекрытии при найденном сдвиге.
    pub overlap_rows: usize,
    /// Доля изменившихся пикселей (без сдвига), попавших в перекрытие.
    ///
    /// Без этой проверки сдвиг «объяснял» бы смену слайда: если изменение
    /// (например, блок в углу) целиком выходит за пределы перекрытия, то
    /// в перекрытии кадры совпадают, хотя ничего не «переехало».
    pub coverage: f64,
}

impl ScrollMatch {
    /// Относительное падение доли различия при сдвиге: 0 — сдвиг ничего
    /// не объяснил, 1 — разница исчезла полностью.
    pub fn drop(&self) -> f64 {
        if self.base_ratio <= 0.0 {
            return 0.0;
        }
        1.0 - self.best_ratio / self.base_ratio
    }
}

/// Проверка «изменение — это прокрутка, а не смена сцены».
///
/// Проверяются две оси: вертикальная (прокрутка страницы) и горизонтальная
/// (прокрутка широкой таблицы вбок — разбор §4.6). Горизонтальная ось
/// считается на транспонированном кадре, поэтому используется тот же код.
///
/// Внутри оси поиск двухступенчатый: сначала грубый поиск сдвига по
/// профилям строк (дёшево), затем уточнение по пикселям в окрестности
/// найденного сдвига (точно, но дорого).
pub fn match_scroll(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    roi: Option<(usize, usize, usize, usize)>,
    params: &ScrollParams,
) -> ScrollMatch {
    let vertical = match_scroll_axis(
        cur,
        reference,
        threshold,
        width,
        height,
        roi,
        params,
        params.max_shift_y,
        ShiftAxis::Vertical,
    );

    // Горизонтальная ось — тот же алгоритм на транспонированном кадре.
    let cur_t = transpose(cur, width, height);
    let ref_t = transpose(reference, width, height);
    let roi_t = roi.map(|(x0, y0, x1, y1)| (y0, x0, y1, x1));
    let horizontal = match_scroll_axis(
        &cur_t,
        &ref_t,
        threshold,
        height,
        width,
        roi_t,
        params,
        params.max_shift_x,
        ShiftAxis::Horizontal,
    );

    // Лучшее объяснение — то, где падение доли различия больше.
    if horizontal.drop() > vertical.drop() {
        horizontal
    } else {
        vertical
    }
}

/// Поиск сдвига вдоль одной оси.
///
/// `max_shift` — предел поиска вдоль оси; `axis` — для отчётности.
fn match_scroll_axis(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    roi: Option<(usize, usize, usize, usize)>,
    params: &ScrollParams,
    max_shift: usize,
    axis: ShiftAxis,
) -> ScrollMatch {
    let mut mask = Mask::new();
    let changed = diff_mask(cur, reference, threshold, width, height, roi, &mut mask);
    let compared = compared_pixels(width, height, roi);
    let base_ratio = if compared == 0 {
        1.0
    } else {
        changed as f64 / compared as f64
    };

    let cur_profile = row_profile(cur, width, height, params.buckets, roi);
    let ref_profile = row_profile(reference, width, height, params.buckets, roi);
    let (shift_rough, _) = best_profile_shift(
        &cur_profile,
        &ref_profile,
        height,
        params.buckets,
        params.min_shift,
        max_shift,
    );

    let best = best_shift_near(
        cur,
        reference,
        threshold,
        width,
        height,
        roi,
        shift_rough,
        2,
        params.min_overlap_samples,
    );

    // Покрытие: какая доля изменившихся пикселей попадает в область,
    // где сдвиг вообще может что-то объяснить.
    let y_start = best.dy.max(0) as usize;
    let y_end = (height as i32 + best.dy).min(height as i32).max(0) as usize;
    let mut in_overlap = 0u64;
    for y in y_start..y_end {
        let row = y * width;
        for x in 0..width {
            if let Some((rx0, ry0, rx1, ry1)) = roi {
                if x >= rx0 && x < rx1 && y >= ry0 && y < ry1 {
                    continue;
                }
            }
            if mask[row + x] == 1 {
                in_overlap += 1;
            }
        }
    }
    let coverage = if changed == 0 {
        0.0
    } else {
        in_overlap as f64 / changed as f64
    };

    let (dy, dx) = match axis {
        ShiftAxis::Vertical => (best.dy, 0),
        ShiftAxis::Horizontal => (0, best.dy),
    };

    ScrollMatch {
        axis,
        dy,
        dx,
        base_ratio,
        best_ratio: best.ratio,
        overlap_rows: best.overlap_rows,
        coverage,
    }
}

/// Транспонировать кадр: (width × height) → (height × width).
///
/// Горизонтальный сдвиг — это вертикальный сдвиг транспонированного кадра,
/// поэтому обе оси считаются одним кодом.
fn transpose(frame: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; width * height];
    for y in 0..height {
        for x in 0..width {
            out[x * height + y] = frame[y * width + x];
        }
    }
    out
}

/// Число пикселей кадра, участвующих в сравнении (без ROI).
fn compared_pixels(width: usize, height: usize, roi: Option<(usize, usize, usize, usize)>) -> u64 {
    let total = (width * height) as u64;
    match roi {
        None => total,
        Some((x0, y0, x1, y1)) => {
            let w = x1.min(width).saturating_sub(x0.min(width)) as u64;
            let h = y1.min(height).saturating_sub(y0.min(height)) as u64;
            total - w * h
        }
    }
}

/// Разница двух кадров при сдвиге `dy` — по перекрывающимся строкам.
///
/// Возвращает: различающиеся пиксели, сравнённые пиксели, строки перекрытия.
fn shift_diff(
    cur: &[u8],
    reference: &[u8],
    threshold: u8,
    width: usize,
    height: usize,
    roi: Option<(usize, usize, usize, usize)>,
    dy: i32,
) -> (u64, u64, usize) {
    let y_start = dy.max(0) as usize;
    let y_end = (height as i32 + dy).min(height as i32).max(0) as usize;
    if y_end <= y_start {
        return (0, 0, 0);
    }

    let mut changed = 0u64;
    let mut compared = 0u64;
    for y in y_start..y_end {
        let row = y * width;
        let ref_row = (y as i32 - dy) as usize * width;
        for x in (0..width).step_by(2) {
            if let Some((rx0, ry0, rx1, ry1)) = roi {
                if x >= rx0 && x < rx1 && y >= ry0 && y < ry1 {
                    continue;
                }
            }
            compared += 1;
            if cur[row + x].abs_diff(reference[ref_row + x]) > threshold {
                changed += 1;
            }
        }
    }

    (changed, compared, y_end - y_start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_scales_with_frame_area() {
        // 1,5 % кадра 480×270 = 1944 px.
        assert_eq!(scene_threshold_px(0.015, 480 * 270), 1944);
        assert_eq!(scene_threshold_px(0.015, 100), 2);
    }

    #[test]
    fn diff_mask_counts_changed_pixels() {
        let reference = vec![10u8; 4 * 4];
        let mut cur = reference.clone();
        cur[0] = 200; // |200 - 10| = 190 > 25
        cur[5] = 30; // |30 - 10| = 20 <= 25 — шум сжатия
        let mut mask = Mask::new();
        let changed = diff_mask(&cur, &reference, 25, 4, 4, None, &mut mask);
        assert_eq!(changed, 1);
        assert_eq!(mask[0], 1);
        assert_eq!(mask[5], 0);
    }

    #[test]
    fn diff_mask_excludes_roi() {
        let reference = vec![10u8; 4 * 4];
        let mut cur = reference.clone();
        cur[0] = 200;
        cur[15] = 200; // пиксель (3,3) — внутри ROI
        let mut mask = Mask::new();
        // ROI — нижний правый пиксель (3,3).
        let changed = diff_mask(&cur, &reference, 25, 4, 4, Some((3, 3, 4, 4)), &mut mask);
        assert_eq!(changed, 1);
        assert_eq!(mask[15], 0);
    }

    #[test]
    fn erode_removes_single_pixel_noise() {
        let mut mask = Mask::new();
        mask.resize(5 * 5, 0);
        mask[2 * 5 + 2] = 1; // одиночный пиксель — курсор
        let mut tmp = Mask::new();
        let mut out = Mask::new();
        erode_3x3(&mask, 5, 5, &mut tmp, &mut out);
        assert_eq!(out.iter().filter(|&&v| v == 1).count(), 0);
    }

    #[test]
    fn erode_keeps_large_block() {
        let mut mask = Mask::new();
        mask.resize(10 * 10, 0);
        for y in 2..8 {
            for x in 2..8 {
                mask[y * 10 + x] = 1;
            }
        }
        let mut tmp = Mask::new();
        let mut out = Mask::new();
        erode_3x3(&mask, 10, 10, &mut tmp, &mut out);
        // Внутренняя часть 4×4 после эрозии.
        assert_eq!(out.iter().filter(|&&v| v == 1).count(), 16);
    }

    #[test]
    fn component_area_counts_only_large_components() {
        let mut mask = Mask::new();
        mask.resize(20 * 20, 0);
        // Крупная компонента 6×6 = 36 px.
        for y in 0..6 {
            for x in 0..6 {
                mask[y * 20 + x] = 1;
            }
        }
        // Мелкая компонента 3×3 = 9 px — курсор.
        for y in 10..13 {
            for x in 10..13 {
                mask[y * 20 + x] = 1;
            }
        }
        let mut labels = Vec::new();
        let mut stack = Vec::new();
        let area = large_component_area(&mask, 20, 20, 20, &mut labels, &mut stack);
        assert_eq!(area, 36);
    }

    #[test]
    fn diagonal_neighbours_join_one_component() {
        let mut mask = Mask::new();
        mask.resize(5 * 5, 0);
        mask[0] = 1;
        mask[6] = 1; // (1,1) по диагонали от (0,0)
        let mut labels = Vec::new();
        let mut stack = Vec::new();
        let area = large_component_area(&mask, 5, 5, 0, &mut labels, &mut stack);
        assert_eq!(area, 2);
    }

    /// Кадр из горизонтальных полос — так выглядит прокручиваемый документ.
    ///
    /// `offset` — на сколько строк содержимое сдвинуто вверх: строка `y`
    /// кадра содержит то, что в опорном кадре было в строке `y + offset`.
    fn striped_frame(offset: usize, width: usize, height: usize) -> Vec<u8> {
        let mut f = vec![0u8; width * height];
        for y in 0..height {
            let src = (y + offset) % height;
            for x in 0..width {
                f[y * width + x] = ((src * 7) % 251) as u8;
            }
        }
        f
    }

    /// Кадр, прокрученный по горизонтали — широкая таблица, уехавшая вбок.
    fn wide_striped_frame(offset: usize, width: usize, height: usize) -> Vec<u8> {
        let mut f = vec![0u8; width * height];
        for y in 0..height {
            for x in 0..width {
                let src = (x + offset) % width;
                f[y * width + x] = ((src * 7) % 251) as u8;
            }
        }
        f
    }

    /// Параметры поиска прокрутки для маленьких тестовых кадров.
    fn scroll_params() -> ScrollParams {
        ScrollParams {
            max_shift_y: 40,
            max_shift_x: 40,
            min_shift: 1,
            min_overlap_samples: 0,
            min_overlap: 0,
            ..ScrollParams::default()
        }
    }

    #[test]
    fn profile_finds_vertical_shift_of_scrolled_content() {
        let w = 120;
        let h = 90;
        let reference = striped_frame(0, w, h);
        let cur = striped_frame(12, w, h);
        let ref_profile = row_profile(&reference, w, h, 8, None);
        let cur_profile = row_profile(&cur, w, h, 8, None);
        // Содержимое ушло вверх на 12 строк — сдвиг отрицательный.
        let (dy, cost) = best_profile_shift(&cur_profile, &ref_profile, h, 8, 1, 40);
        assert_eq!(dy, -12, "сдвиг должен быть найден");
        assert!(cost < 1.0, "разница профилей при сдвиге должна быть нулевой");
    }

    #[test]
    fn best_shift_detects_scroll() {
        let w = 120;
        let h = 90;
        let reference = striped_frame(0, w, h);
        let cur = striped_frame(12, w, h);
        let m = best_shift(&cur, &reference, 25, w, h, None, 40, 0);
        assert_eq!(m.dy, -12, "сдвиг должен быть найден");
        assert!(m.ratio < 0.05, "в перекрытии разницы быть не должно: {}", m.ratio);
    }

    #[test]
    fn best_shift_rejects_unrelated_content() {
        let w = 120;
        let h = 90;
        let reference = striped_frame(0, w, h);
        let mut cur = striped_frame(0, w, h);
        for i in 0..(w * h / 2) {
            cur[i] = 255 - cur[i];
        }
        let m = best_shift(&cur, &reference, 25, w, h, None, 40, 0);
        // Сдвиг может объяснить лишь часть различия — но не всю: иначе
        // смена слайда была бы принята за прокрутку.
        assert!(
            m.ratio > 0.1,
            "другое содержимое не объясняется сдвигом: {}",
            m.ratio
        );
    }

    #[test]
    fn best_shift_ignores_camera_roi() {
        let w = 120;
        let h = 90;
        let mut reference = striped_frame(0, w, h);
        let mut cur = reference.clone();
        // Правая колонка (ROI) отличается — как шевеление веб-камеры.
        for y in 0..h {
            for x in 100..w {
                reference[y * w + x] = 10;
                cur[y * w + x] = 240;
            }
        }
        let roi = Some((100usize, 0usize, w, h));
        let m = best_shift(&cur, &reference, 25, w, h, roi, 10, 0);
        assert!(
            m.ratio < 0.05,
            "ROI должен исключаться из сравнения: {}",
            m.ratio
        );
    }

    #[test]
    fn match_scroll_reports_drop_for_scrolled_content() {
        let w = 120;
        let h = 90;
        let reference = striped_frame(0, w, h);
        let cur = striped_frame(12, w, h);
        let m = match_scroll(&cur, &reference, 25, w, h, None, &scroll_params());
        assert_eq!(m.dy, -12);
        assert!(m.base_ratio > 0.5, "без сдвига кадры разные: {}", m.base_ratio);
        assert!(m.best_ratio < 0.05, "при сдвиге разницы нет: {}", m.best_ratio);
        assert!(m.drop() > 0.9, "падение доли различия: {}", m.drop());
    }

    #[test]
    fn match_scroll_rejects_unrelated_content() {
        let w = 120;
        let h = 90;
        let reference = striped_frame(0, w, h);
        let mut cur = striped_frame(0, w, h);
        for i in 0..(w * h / 2) {
            cur[i] = 255 - cur[i];
        }
        let m = match_scroll(&cur, &reference, 25, w, h, None, &scroll_params());
        // Порог детектора: падение доли различия меньше 0,9 — сдвиг не
        // объяснил изменение, значит это смена сцены.
        assert!(
            m.drop() < 0.9,
            "другое содержимое не объясняется сдвигом: drop={}",
            m.drop()
        );
    }

    #[test]
    fn match_scroll_finds_horizontal_shift() {
        let w = 120;
        let h = 90;
        let reference = wide_striped_frame(0, w, h);
        let cur = wide_striped_frame(12, w, h);
        let m = match_scroll(&cur, &reference, 25, w, h, None, &scroll_params());
        assert_eq!(m.axis, ShiftAxis::Horizontal, "сдвиг должен быть горизонтальным");
        assert_eq!(m.dx, -12, "сдвиг должен быть найден");
        assert!(m.best_ratio < 0.05, "при сдвиге разницы нет: {}", m.best_ratio);
        assert!(m.drop() > 0.9, "падение доли различия: {}", m.drop());
    }

    #[test]
    fn shifted_diff_clears_for_scroll() {
        let w = 120;
        let h = 90;
        let reference = striped_frame(0, w, h);
        let cur = striped_frame(12, w, h);
        let mut mask = Mask::new();
        // Содержимое ушло вверх на 12 строк → dy = -12.
        let (changed, compared) = diff_mask_shifted(&cur, &reference, 25, w, h, -12, None, &mut mask);
        assert!(
            changed * 100 < compared,
            "при сдвиге разница должна исчезнуть: {changed} из {compared}"
        );
    }

    #[test]
    fn shifted_diff_stays_for_unrelated_content() {
        let w = 120;
        let h = 90;
        let reference = striped_frame(0, w, h);
        let mut cur = striped_frame(0, w, h);
        for i in 0..(w * h / 2) {
            cur[i] = 255 - cur[i];
        }
        let mut mask = Mask::new();
        let (changed, compared) = diff_mask_shifted(&cur, &reference, 25, w, h, 0, None, &mut mask);
        assert!(
            changed * 10 > compared,
            "другое содержимое не объясняется сдвигом: {changed} из {compared}"
        );
    }
}
