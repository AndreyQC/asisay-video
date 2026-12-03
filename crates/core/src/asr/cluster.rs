//! Кластеризация эмбеддингов голоса (REQ-00010).
//!
//! Агломеративное слияние: сначала каждое окно — отдельный кластер, затем
//! похожие кластеры сливаются, пока косинус сумм векторов не ниже порога.
//! Так результат не зависит от порядка окон: жадный «первого совпадения»
//! алгоритм закреплял за голосом первое случайное окно и дробил запись на
//! лишние спикеры.
//!
//! ## Скорость
//!
//! Прямой перебор на каждом шаге считает косинус сумм векторов для каждой
//! пары живых кластеров: сложность O(n³·d), где n — число окон, d —
//! размерность эмбеддинга. На эталонной записи (2199 окон, 192 измерения)
//! это около шести минут CPU — на двухчасовой записи часы.
//!
//! Здесь тот же алгоритм, но с матрицей скалярных произведений сумм
//! кластеров: после слияния пересчитывается ровно одна строка матрицы, а
//! поиск самой похожей пары идёт по готовым значениям. Сложность поиска —
//! O(n³) простых умножений вместо O(n³·d) умножений и делений, то есть
//! время падает примерно в d раз (замеры — в карточке беклога
//! `20261202_746`).
//!
//! ## Результат не меняется
//!
//! Сходство пары считается той же формулой и в том же порядке, что и раньше
//! (`dot / (na.sqrt() * nb.sqrt())`), а при равенстве сходств побеждает та же
//! пара — первая в порядке обхода. Тест `fast_matches_direct` сверяет оба
//! пути на детерминированных случайных данных.
//!
//! ## Предел по памяти
//!
//! Матрица — это n² значений f32: при 8192 окон это 256 МБ. Длиннее записи
//! уходят на прямой путь (`cluster_direct`): он медленный, но памяти не
//! ест. Какой предел длины записи приемлем для MVP — открытый вопрос
//! владельца (карточка `20261202_746`).

use super::AsrParams;

/// Допуск отбора кандидатов: насколько быстрая оценка сходства может
/// отличаться от точной, чтобы пара с максимумом не выпала из отбора.
///
/// Быстрая оценка отличается от точной только округлением при умножении на
/// обратные корни: относительная ошибка — единицы последнего разряда f32.
/// Допуск в 1e-5 перекрывает её с запасом.
const CANDIDATE_EPS: f32 = 1e-5;

/// Предел числа кандидатов за шаг: больше — считаем точно по всем парам.
///
/// Много кандидатов бывает на вырожденных данных (например, когда векторы
/// совпадают). Тогда точный перебор всех пар всё равно дешевле: он берёт
/// готовые значения матрицы, без умножений по размерности эмбеддинга.
const MAX_CANDIDATES: usize = 100_000;

/// Предел числа окон, для которых держится матрица сходств.
///
/// Матрица — n² значений f32: при 8192 окон это 256 МБ, при 4096 — 64 МБ.
/// Больше — прямой путь без матрицы.
const MAX_MATRIX_WINDOWS: usize = 8192;

/// Кластеризовать эмбеддинги по сходству голосов.
///
/// Возвращает метку кластера для каждого окна: `None` — окно без эмбеддинга,
/// оно в кластеризации не участвует.
pub fn cluster(embeddings: &[Option<Vec<f32>>], params: &AsrParams) -> Vec<Option<usize>> {
    let total = embeddings.len();
    let (vectors, owners) = collect(embeddings);
    if vectors.is_empty() {
        return vec![None; total];
    }
    if vectors.len() > MAX_MATRIX_WINDOWS {
        return cluster_direct(&vectors, &owners, total, params);
    }
    cluster_fast(&vectors, &owners, total, params)
}

/// Окна с эмбеддингами и их номера в исходном списке.
fn collect(embeddings: &[Option<Vec<f32>>]) -> (Vec<Vec<f32>>, Vec<usize>) {
    let mut vectors: Vec<Vec<f32>> = Vec::new();
    let mut owners: Vec<usize> = Vec::new();
    for (index, embedding) in embeddings.iter().enumerate() {
        if let Some(vector) = embedding {
            vectors.push(vector.clone());
            owners.push(index);
        }
    }
    (vectors, owners)
}

/// Состояние кластеризации: суммы векторов кластеров и принадлежность окон.
struct ClusterState {
    /// Сумма векторов окон кластера (по id кластера).
    sums: Vec<Vec<f32>>,
    /// Номер окна, на котором кластер появился впервые — по нему нумеруются
    /// спикеры.
    first: Vec<usize>,
    /// Кластер, в котором сейчас находится каждое окно.
    owner_cluster: Vec<usize>,
    /// Живые кластеры в порядке появления.
    alive: Vec<usize>,
}

impl ClusterState {
    fn new(vectors: &[Vec<f32>], owners: &[usize]) -> Self {
        let count = vectors.len();
        Self {
            sums: vectors.to_vec(),
            first: owners.to_vec(),
            owner_cluster: (0..count).collect(),
            alive: (0..count).collect(),
        }
    }

    /// Слить кластер `right` в `left`.
    ///
    /// Живой остаётся `left`, его сумма увеличивается на сумму `right`,
    /// номер кластера — минимум из двух (порядок первого появления).
    fn merge(&mut self, left: usize, right: usize) {
        let merged = std::mem::take(&mut self.sums[right]);
        for (index, value) in merged.iter().enumerate() {
            self.sums[left][index] += value;
        }
        self.first[left] = self.first[left].min(self.first[right]);
        for cluster in self.owner_cluster.iter_mut() {
            if *cluster == right {
                *cluster = left;
            }
        }
        self.alive.retain(|&cluster| cluster != right);
    }

    /// Номера кластеров — по порядку первого появления.
    fn labels(&self, owners: &[usize], total: usize) -> Vec<Option<usize>> {
        let count = self.sums.len();
        let mut labels: Vec<Option<usize>> = vec![None; total];
        let mut order = self.alive.clone();
        order.sort_by_key(|&cluster| self.first[cluster]);
        let mut number = vec![usize::MAX; count];
        for (index, &cluster) in order.iter().enumerate() {
            number[cluster] = index;
        }
        for (position, &owner) in owners.iter().enumerate() {
            labels[owner] = Some(number[self.owner_cluster[position]]);
        }
        labels
    }
}

/// Кластеризация через матрицу сходств — основной путь.
fn cluster_fast(
    vectors: &[Vec<f32>],
    owners: &[usize],
    total: usize,
    params: &AsrParams,
) -> Vec<Option<usize>> {
    let count = vectors.len();
    let mut state = ClusterState::new(vectors, owners);

    // Матрица скалярных произведений сумм кластеров: `dots[i * count + j]`.
    // Значения точные — тем же порядком сложения, что и в прямом переборе.
    let mut dots = vec![0.0f32; count * count];
    for i in 0..count {
        for j in i..count {
            let value = dot(&state.sums[i], &state.sums[j]);
            dots[i * count + j] = value;
            dots[j * count + i] = value;
        }
    }
    // Суммы квадратов сумм кластеров — знаменатель сходства.
    let mut squares: Vec<f32> = state.sums.iter().map(|sum| sq_sum(sum)).collect();
    // Обратные корни — для быстрой оценки сходства при поиске пары.
    let mut inverse: Vec<f32> = squares.iter().map(|value| inverse_norm(*value)).collect();

    while state.alive.len() > 1 {
        let Some((score, left, right)) = best_pair(&state, &dots, &squares, &inverse, count)
        else {
            break;
        };
        // Слияние — только по порогу сходства. Лимит спикеров применяется
        // после кластеризации (`limit_speakers`): пока он участвовал здесь,
        // длинная запись схлопывалась в один голос (задача 20261129_653).
        if score < params.speaker_threshold {
            break;
        }

        state.merge(left, right);
        squares[left] = sq_sum(&state.sums[left]);
        inverse[left] = inverse_norm(squares[left]);
        refresh_row(&mut dots, &state, left, count);
    }

    state.labels(owners, total)
}

/// Прямой перебор пар — эталонная реализация (задача `20261202_746`).
///
/// Оставлена как эталон: `cluster_fast` обязана давать тот же результат
/// побитово. Используется и как запасной путь, когда окон слишком много для
/// матрицы сходств.
fn cluster_direct(
    vectors: &[Vec<f32>],
    owners: &[usize],
    total: usize,
    params: &AsrParams,
) -> Vec<Option<usize>> {
    let mut state = ClusterState::new(vectors, owners);
    while state.alive.len() > 1 {
        let mut best: Option<(f32, usize, usize)> = None;
        for (position, &left) in state.alive.iter().enumerate() {
            for &right in state.alive.iter().skip(position + 1) {
                let score = cosine(&state.sums[left], &state.sums[right]);
                if best.map(|(current, _, _)| score > current).unwrap_or(true) {
                    best = Some((score, left, right));
                }
            }
        }
        let Some((score, left, right)) = best else {
            break;
        };
        if score < params.speaker_threshold {
            break;
        }
        state.merge(left, right);
    }
    state.labels(owners, total)
}

/// Найти пару живых кластеров с максимальным сходством.
///
/// Порядок обхода пар — как в прямом переборе: сначала левый кластер по
/// порядку живых, потом правый после него. При равенстве сходств побеждает
/// первая пара в этом порядке.
fn best_pair(
    state: &ClusterState,
    dots: &[f32],
    squares: &[f32],
    inverse: &[f32],
    count: usize,
) -> Option<(f32, usize, usize)> {
    // Шаг 1: быстрый поиск максимума — умножения вместо делений.
    let mut approx_max = f32::NEG_INFINITY;
    for (position, &left) in state.alive.iter().enumerate() {
        let row = &dots[left * count..(left + 1) * count];
        let scale = inverse[left];
        for &right in state.alive.iter().skip(position + 1) {
            let approx = row[right] * scale * inverse[right];
            if approx > approx_max {
                approx_max = approx;
            }
        }
    }
    if approx_max == f32::NEG_INFINITY {
        return None;
    }

    // Шаг 2: кандидаты — пары в окне допуска от найденного максимума. Их
    // немного: вторая пара по сходству обычно отстаёт на десятые доли.
    let limit = approx_max - CANDIDATE_EPS;
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    let mut overflow = false;
    'search: for (position, &left) in state.alive.iter().enumerate() {
        let row = &dots[left * count..(left + 1) * count];
        let scale = inverse[left];
        for &right in state.alive.iter().skip(position + 1) {
            if row[right] * scale * inverse[right] >= limit {
                if candidates.len() == MAX_CANDIDATES {
                    overflow = true;
                    break 'search;
                }
                candidates.push((left, right));
            }
        }
    }

    // Шаг 3: точный выбор пары. Сходство считается той же формулой, что и в
    // прямом переборе, поэтому результат совпадает побитово.
    let mut best: Option<(f32, usize, usize)> = None;
    if overflow {
        // Кандидатов слишком много (вырожденные данные) — считаем точно
        // все пары: это всё те же готовые значения матрицы.
        for (position, &left) in state.alive.iter().enumerate() {
            for &right in state.alive.iter().skip(position + 1) {
                let score = score_exact(dots, squares, count, left, right);
                if best.map(|(current, _, _)| score > current).unwrap_or(true) {
                    best = Some((score, left, right));
                }
            }
        }
    } else {
        for &(left, right) in &candidates {
            let score = score_exact(dots, squares, count, left, right);
            if best.map(|(current, _, _)| score > current).unwrap_or(true) {
                best = Some((score, left, right));
            }
        }
    }
    best
}

/// Пересчитать строку и столбец матрицы для изменившегося кластера.
///
/// После слияния сумма кластера меняется, поэтому меняются и все её
/// скалярные произведения с живыми кластерами. Пересчёт — только для них:
/// произведения остальных пар не меняются.
fn refresh_row(dots: &mut [f32], state: &ClusterState, left: usize, count: usize) {
    for &other in &state.alive {
        if other == left {
            continue;
        }
        let value = dot(&state.sums[left], &state.sums[other]);
        dots[left * count + other] = value;
        dots[other * count + left] = value;
    }
    dots[left * count + left] = sq_sum(&state.sums[left]);
}

/// Точное сходство пары кластеров — та же формула, что в `cosine`.
fn score_exact(dots: &[f32], squares: &[f32], count: usize, left: usize, right: usize) -> f32 {
    let na = squares[left];
    let nb = squares[right];
    if na <= f32::EPSILON || nb <= f32::EPSILON {
        return 0.0;
    }
    dots[left * count + right] / (na.sqrt() * nb.sqrt())
}

/// Скалярное произведение векторов.
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        sum += x * y;
    }
    sum
}

/// Сумма квадратов вектора.
pub fn sq_sum(a: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for value in a {
        sum += value * value;
    }
    sum
}

/// Обратный корень из суммы квадратов: нулевой вектор даёт ноль.
fn inverse_norm(square: f32) -> f32 {
    if square <= f32::EPSILON {
        0.0
    } else {
        1.0 / square.sqrt()
    }
}

/// Косинусное сходство векторов.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let na = sq_sum(a);
    let nb = sq_sum(b);
    if na <= f32::EPSILON || nb <= f32::EPSILON {
        return 0.0;
    }
    dot(a, b) / (na.sqrt() * nb.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asr::speaker::normalize;
    use std::collections::HashSet;

    /// Детерминированный шум (LCG): тесты не должны зависеть от RNG.
    struct Jitter {
        seed: u32,
        scale: f32,
    }

    impl Jitter {
        fn new(seed: u32, scale: f32) -> Self {
            Self { seed, scale }
        }

        /// Значение в диапазоне [-scale / 2, scale / 2].
        fn next(&mut self) -> f32 {
            self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((self.seed >> 8) as f32 / 16_777_216.0) * self.scale - self.scale / 2.0
        }
    }

    /// Регрессия: кластеризация не сливает кластеры ниже порога
    /// (задача 20261129_653).
    ///
    /// Раньше лимит спикеров участвовал в самом слиянии: пока живых
    /// кластеров было больше лимита, слияние шло независимо от сходства, и
    /// на длинной записи материал стягивался в один голос. Теперь слияние
    /// идёт только по порогу, а лимит применяется после кластеризации.
    ///
    /// Геометрия: 12 групп по 20 окон, внутри группы векторы почти
    /// совпадают, между группами — ортогональны (сходство ниже порога).
    /// Старое поведение стягивало 12 групп в 4 (лимит сработал), новое
    /// сохраняет все 12.
    #[test]
    fn cluster_respects_threshold_over_speaker_limit() {
        let params = AsrParams {
            speaker_threshold: 0.45,
            max_speakers: 4,
            ..AsrParams::default()
        };
        let groups = 12;
        let per_group = 20;
        let mut jitter = Jitter::new(0x1234_5678, 0.1);
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        for group in 0..groups {
            let mut base = vec![0.0f32; groups];
            base[group] = 1.0;
            for _ in 0..per_group {
                let vector: Vec<f32> = base.iter().map(|value| value + jitter.next()).collect();
                embeddings.push(Some(normalize(&vector)));
            }
        }

        let labels = cluster(&embeddings, &params);
        let distinct = labels.iter().flatten().collect::<HashSet<_>>().len();
        assert_eq!(
            distinct, groups,
            "кластеры не должны сливаться ниже порога — лимит спикеров не причина"
        );
    }

    /// Главное свойство ускорения: быстрый путь даёт тот же результат, что и
    /// прямой перебор (задача 20261202_746).
    #[test]
    fn fast_matches_direct() {
        let mut jitter = Jitter::new(0x00C0_FFEE, 1.0);
        for (threshold, voices, windows) in [
            (0.45f32, 5usize, 40usize),
            (0.6, 8, 60),
            (0.3, 3, 25),
            (0.9, 4, 30),
        ] {
            let dim = 16;
            let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
            for _ in 0..windows {
                let voice = (embeddings.len() * 7) % voices;
                let vector: Vec<f32> = (0..dim)
                    .map(|index| {
                        let base = if index == voice { 1.0 } else { 0.0 };
                        base + jitter.next() * 0.3
                    })
                    .collect();
                embeddings.push(Some(normalize(&vector)));
            }
            let params = AsrParams {
                speaker_threshold: threshold,
                ..AsrParams::default()
            };
            let (vectors, owners) = collect(&embeddings);
            let fast = cluster_fast(&vectors, &owners, embeddings.len(), &params);
            let direct = cluster_direct(&vectors, &owners, embeddings.len(), &params);
            assert_eq!(
                fast, direct,
                "быстрый путь должен совпадать с прямым перебором (порог {threshold})"
            );
        }
    }

    /// Ускорение не меняет результат и на данных с близкими сходствами —
    /// там, где пары конкурируют за первое место.
    #[test]
    fn fast_matches_direct_on_tight_clusters() {
        let mut jitter = Jitter::new(0x0BAD_C0DE, 1.0);
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        for index in 0..120 {
            // Три почти совпадающих голоса: сходства между окнами разных
            // голосов отличаются в последних разрядах — отбор кандидатов
            // должен выбрать ту же пару, что и прямой перебор.
            let mut vector = vec![0.0f32; 8];
            let voice = index % 3;
            for slot in 0..8 {
                vector[slot] = if slot == voice { 1.0 } else { 0.0 };
            }
            for slot in 0..8 {
                vector[slot] += jitter.next() * 0.01;
            }
            embeddings.push(Some(normalize(&vector)));
        }
        let params = AsrParams {
            speaker_threshold: 0.5,
            ..AsrParams::default()
        };
        let (vectors, owners) = collect(&embeddings);
        let fast = cluster_fast(&vectors, &owners, embeddings.len(), &params);
        let direct = cluster_direct(&vectors, &owners, embeddings.len(), &params);
        assert_eq!(fast, direct, "конкурирующие пары должны выбираться одинаково");
    }

    /// Повторный прогон даёт тот же результат: детерминизм.
    #[test]
    fn clustering_is_deterministic() {
        let mut jitter = Jitter::new(0x1357_9BDF, 1.0);
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        for _ in 0..80 {
            let mut vector: Vec<f32> = (0..12).map(|_| jitter.next()).collect();
            embeddings.push(Some(normalize(&mut vector)));
        }
        let params = AsrParams::default();
        let first = cluster(&embeddings, &params);
        let second = cluster(&embeddings, &params);
        assert_eq!(first, second, "кластеризация обязана быть детерминированной");
    }

    #[test]
    fn similar_vectors_share_cluster() {
        let a = normalize(&[1.0, 0.0, 0.0]);
        let b = normalize(&[0.99, 0.1, 0.0]);
        let c = normalize(&[0.0, 1.0, 0.0]);
        let params = AsrParams {
            speaker_threshold: 0.9,
            ..AsrParams::default()
        };
        let labels = cluster(&[Some(a), Some(b), Some(c)], &params);
        assert_eq!(labels[0], Some(0));
        assert_eq!(labels[1], Some(0), "похожий голос — тот же кластер");
        assert_eq!(labels[2], Some(1), "другой голос — новый кластер");
    }

    #[test]
    fn missing_embedding_leaves_label_empty() {
        let params = AsrParams::default();
        let labels = cluster(&[None, Some(vec![1.0, 0.0])], &params);
        assert_eq!(labels[0], None);
        assert_eq!(labels[1], Some(0));
    }

    #[test]
    fn partition_does_not_depend_on_window_order() {
        let params = AsrParams {
            speaker_threshold: 0.9,
            ..AsrParams::default()
        };
        let a = normalize(&[1.0, 0.0, 0.0]);
        let b = normalize(&[0.99, 0.1, 0.0]);
        let c = normalize(&[0.0, 1.0, 0.0]);
        let forward = cluster(
            &[Some(a.clone()), Some(b.clone()), Some(c.clone())],
            &params,
        );
        let backward = cluster(&[Some(c), Some(b), Some(a)], &params);

        assert_eq!(forward[0], forward[1], "похожие голоса — один кластер");
        assert_ne!(forward[0], forward[2], "разные голоса — разные кластеры");
        assert_eq!(backward[1], backward[2], "порядок окон не меняет разбиение");
        assert_ne!(backward[0], backward[1]);
    }

    #[test]
    fn speaker_numbers_follow_first_appearance() {
        let params = AsrParams {
            speaker_threshold: 0.9,
            ..AsrParams::default()
        };
        let a = normalize(&[1.0, 0.0, 0.0]);
        let c = normalize(&[0.0, 1.0, 0.0]);
        let labels = cluster(&[Some(a.clone()), Some(c.clone()), Some(a)], &params);
        assert_eq!(
            labels,
            vec![Some(0), Some(1), Some(0)],
            "номера — по порядку первого появления"
        );
    }

    /// Сверка на эталонной записи: метки по каждому окну должны совпасть с
    /// прямым перебором (задача 20261202_746).
    ///
    /// Тест медленный (прямой перебор на 2199 окон — минуты) и требует дампа,
    /// который в git не лежит. Поэтому он отмечен `#[ignore]` и запускается
    /// вручную:
    ///
    /// ```text
    /// cargo test --release -p asisay-video-core etalon_dump -- --ignored
    /// ```
    ///
    /// Дамп кладётся в `probe_out/dump_etalon/embeddings.json` относительно
    /// корня репозитория; без файла тест молча пропускается.
    #[test]
    #[ignore = "нужен эталонный дамп; запускается вручную"]
    fn etalon_dump_matches_direct() {
        let path = std::path::Path::new("../../probe_out/dump_etalon/embeddings.json");
        if !path.exists() {
            eprintln!("эталонного дампа нет — сверка пропущена");
            return;
        }
        let raw = std::fs::read_to_string(path).expect("дамп читается");
        let dump: serde_json::Value = serde_json::from_str(&raw).expect("дамп — валидный JSON");
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        for window in dump["windows"].as_array().into_iter().flatten() {
            let vector = window["vec"].as_array().map(|values| {
                values
                    .iter()
                    .map(|value| value.as_f64().unwrap_or(0.0) as f32)
                    .collect::<Vec<f32>>()
            });
            embeddings.push(vector);
        }
        let mut params = AsrParams::default();
        if let Some(value) = dump["params"]["threshold"].as_f64() {
            params.speaker_threshold = value as f32;
        }
        if let Some(value) = dump["params"]["max_speakers"].as_u64() {
            params.max_speakers = value as usize;
        }

        let (vectors, owners) = collect(&embeddings);
        let fast = cluster_fast(&vectors, &owners, embeddings.len(), &params);
        let direct = cluster_direct(&vectors, &owners, embeddings.len(), &params);
        assert_eq!(
            fast, direct,
            "на эталонной записи метки по окнам не должны разойтись"
        );
    }

    #[test]
    fn cosine_of_orthogonal_vectors_is_zero() {
        let a = [1.0, 0.0];
        let b = [0.0, 1.0];
        assert!(cosine(&a, &b).abs() < 1e-6);
        assert!((cosine(&a, &a) - 1.0).abs() < 1e-6);
    }
}
