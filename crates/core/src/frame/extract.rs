//! Извлечение кадров сцен через FFmpeg — REQ-00005.
//!
//! Кадр берётся в полном разрешении записи: уменьшенный кадр детекта
//! (480×270) годится для сравнения, но не для OCR — мелкий текст в нём
//! нечитаем. Апскейл и бинаризация делаются в Rust (см. [`super::prep`]).
//!
//! Кадры сцен извлекаются **параллельно**: обработка одного кадра (апскейл
//! 3× + бинаризация + запись PNG) занимает больше секунды, поэтому сцены
//! разбираются по потокам. Порядок файлов сохраняется: имя кадра
//! определяется позицией сцены, а не порядком завершения работы.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::scene::FfmpegTools;
use crate::PipelineError;

use super::FrameParams;

/// Число потоков извлечения по умолчанию: ядра процессора, но не больше 8.
///
/// Восемь — ориентир из REQ-00005 (производительность OCR на 8 ядрах);
/// больше потоков не даёт выигрыша, FFmpeg и PNG-энкодер уже грузят CPU.
pub const DEFAULT_MAX_THREADS: usize = 8;

/// Извлечь кадры сцен и записать их как PNG в `out_dir`.
///
/// `scene_ids` — идентификаторы сцен, `indices` — номера кадров в исходном
/// видео (опорные кадры сцен). Имя файла определяется идентификатором сцены,
/// а не её позицией: после разбивки имена уже существующих кадров не
/// переименовываются (REQ-00020).
///
/// Возвращает пути к записанным файлам в том же порядке.
pub fn extract_scene_frames(
    video: &Path,
    scene_ids: &[u32],
    indices: &[u64],
    fps: f64,
    width: u32,
    height: u32,
    out_dir: &Path,
    tools: &FfmpegTools,
    params: &FrameParams,
) -> Result<Vec<PathBuf>, PipelineError> {
    if fps <= 0.0 {
        return Err(PipelineError::Invalid(format!(
            "некорректная частота кадров: {fps}"
        )));
    }
    if scene_ids.len() != indices.len() {
        return Err(PipelineError::Invalid(format!(
            "сцен и опорных кадров разное число: {} и {}",
            scene_ids.len(),
            indices.len()
        )));
    }
    std::fs::create_dir_all(out_dir)?;

    let paths: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::with_capacity(indices.len()));
    let errors: Mutex<Vec<PipelineError>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);

    let threads = thread_count(indices.len());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let position = next.fetch_add(1, Ordering::Relaxed);
                    if position >= indices.len() {
                        break;
                    }
                    match extract_one(
                        video,
                        indices[position],
                        fps,
                        width,
                        height,
                        out_dir,
                        tools,
                        params,
                        scene_ids[position],
                    ) {
                        Ok(path) => paths.lock().expect("счётчик путей").push((position, path)),
                        // Ошибка одного кадра не должна блокировать остальные.
                        Err(error) => errors.lock().expect("счётчик ошибок").push(error),
                    }
                }
            });
        }
    });

    let first_error = errors.into_inner().expect("счётчик ошибок").into_iter().next();
    if let Some(error) = first_error {
        return Err(error);
    }

    let mut paths = paths.into_inner().expect("счётчик путей");
    paths.sort_by_key(|(position, _)| *position);
    Ok(paths.into_iter().map(|(_, path)| path).collect())
}

/// Извлечь и обработать один кадр сцены.
fn extract_one(
    video: &Path,
    index: u64,
    fps: f64,
    width: u32,
    height: u32,
    out_dir: &Path,
    tools: &FfmpegTools,
    params: &FrameParams,
    scene_id: u32,
) -> Result<PathBuf, PipelineError> {
    let time = index as f64 / fps;
    let raw = tools.grab_gray_frame(video, time, width, height)?;
    let image = super::prep::prepare(&raw, width, height, params)?;
    let path = out_dir.join(asisay_video_format::frame_file_name(scene_id));
    image
        .save(&path)
        .map_err(|e| PipelineError::Io(format!("запись кадра {}: {e}", path.display())))?;
    Ok(path)
}

/// Число потоков извлечения: ядра, но не больше лимита и не больше числа сцен.
pub fn thread_count(scenes: usize) -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    cores.min(DEFAULT_MAX_THREADS).min(scenes.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_fps() {
        let tools = FfmpegTools::new("ffmpeg", "ffprobe");
        let err = extract_scene_frames(
            Path::new("video.mp4"),
            &[0],
            &[0],
            0.0,
            1920,
            1080,
            Path::new("out"),
            &tools,
            &FrameParams::default(),
        )
        .expect_err("нулевая частота кадров");
        assert!(err.to_string().contains("частота кадров"));
    }

    #[test]
    fn thread_count_is_bounded_by_scenes() {
        assert_eq!(thread_count(0), 1);
        assert_eq!(thread_count(1), 1);
        assert!(thread_count(100) <= DEFAULT_MAX_THREADS);
    }
}
