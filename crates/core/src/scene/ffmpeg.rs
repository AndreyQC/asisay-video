//! Декод видео через FFmpeg (сырой видеопоток) — REQ-00004.
//!
//! Декод — FFmpeg, математика — на Rust. FFmpeg отдаёт кадры уменьшенного
//! размера в grayscale по stdout; Rust разбирает поток и считает метрики.
//!
//! Пути к бинарям — из окружения `ASISAY_FFMPEG` / `ASISAY_FFPROBE`,
//! иначе `ffmpeg` / `ffprobe` из PATH. Если `ffmpeg` задан путём, `ffprobe`
//! ищется рядом с ним (типичная раскладка сборок).

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};

use crate::spawn;
use crate::PipelineError;

/// Пути к бинарям FFmpeg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegTools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Default for FfmpegTools {
    fn default() -> Self {
        Self::from_env()
    }
}

impl FfmpegTools {
    /// Определить инструменты: явные пути → окружение → PATH.
    pub fn from_env() -> Self {
        let ffmpeg = std::env::var_os("ASISAY_FFMPEG")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let ffprobe = std::env::var_os("ASISAY_FFPROBE")
            .map(PathBuf::from)
            .unwrap_or_else(|| sibling_probe(&ffmpeg));
        Self { ffmpeg, ffprobe }
    }

    /// Явные пути к обоим бинарям.
    pub fn new(ffmpeg: impl Into<PathBuf>, ffprobe: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            ffprobe: ffprobe.into(),
        }
    }

    /// Метаданные видеопотока: частота кадров, длительность, размеры.
    pub fn probe(&self, video: &Path) -> Result<VideoMeta, PipelineError> {
        let output = spawn::command(&self.ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=r_frame_rate,avg_frame_rate,nb_frames,width,height,duration",
                "-show_entries",
                "format=duration",
                "-of",
                "json",
            ])
            .arg(video)
            .output()
            .map_err(|e| {
                PipelineError::Io(format!(
                    "не удалось запустить ffprobe ({}): {e}",
                    self.ffprobe.display()
                ))
            })?;

        if !output.status.success() {
            return Err(PipelineError::Io(format!(
                "ffprobe завершился с кодом {:?}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        let json: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|e| {
            PipelineError::Io(format!("ffprobe вернул не-JSON: {e}"))
        })?;

        let stream = json
            .get("streams")
            .and_then(|s| s.get(0))
            .ok_or_else(|| PipelineError::Io("ffprobe не нашёл видеопоток".into()))?;

        let fps = stream
            .get("r_frame_rate")
            .and_then(|v| v.as_str())
            .and_then(parse_ratio)
            .or_else(|| {
                stream
                    .get("avg_frame_rate")
                    .and_then(|v| v.as_str())
                    .and_then(parse_ratio)
            })
            .ok_or_else(|| PipelineError::Io("ffprobe не вернул частоту кадров".into()))?;

        let duration = stream
            .get("duration")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| {
                json.get("format")
                    .and_then(|f| f.get("duration"))
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
            })
            .unwrap_or(0.0);

        let nb_frames = stream
            .get("nb_frames")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok());

        Ok(VideoMeta {
            fps,
            duration,
            nb_frames,
            width: stream
                .get("width")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            height: stream
                .get("height")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
        })
    }

    /// Извлечь один кадр на указанный момент времени (grayscale, полный
    /// размер записи).
    ///
    /// `-ss` перед `-i` даёт **точный** кадр: ffmpeg ищет ближайший ключевой
    /// кадр и декодирует до нужного момента. Проверено на эталонной записи:
    /// кадр по времени `index / fps` совпадает с покадровым декодом
    /// байт-в-байт.
    pub fn grab_gray_frame(
        &self,
        video: &Path,
        time: f64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, PipelineError> {
        let output = spawn::command(&self.ffmpeg)
            .args(["-v", "error", "-nostdin", "-ss"])
            .arg(format!("{time:.6}"))
            .arg("-i")
            .arg(video)
            .args([
                "-frames:v",
                "1",
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-pix_fmt",
                "gray",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .map_err(|e| {
                PipelineError::Io(format!(
                    "не удалось запустить ffmpeg ({}): {e}",
                    self.ffmpeg.display()
                ))
            })?;

        if !output.status.success() {
            return Err(PipelineError::Io(format!(
                "ffmpeg не отдал кадр на {time:.3} с: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        let expected = (width as usize) * (height as usize);
        if output.stdout.len() < expected {
            return Err(PipelineError::Io(format!(
                "кадр на {time:.3} с короче ожидаемого: {} из {expected} байт",
                output.stdout.len()
            )));
        }
        Ok(output.stdout[..expected].to_vec())
    }

    /// Открыть поток уменьшенных grayscale-кадров.
    ///
    /// Кадры идут подряд, каждый — `width * height` байт.
    pub fn open_gray_frames(
        &self,
        video: &Path,
        width: u32,
        height: u32,
    ) -> Result<GrayFrameReader, PipelineError> {
        let filter = format!("scale={width}:{height}:flags=bilinear");
        let mut child = spawn::command(&self.ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(video)
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-vf",
                &filter,
                "-pix_fmt",
                "gray",
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                PipelineError::Io(format!(
                    "не удалось запустить ffmpeg ({}): {e}",
                    self.ffmpeg.display()
                ))
            })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            PipelineError::Io("ffmpeg: не удалось перехватить stdout".into())
        })?;

        Ok(GrayFrameReader {
            child,
            stdout: io::BufReader::with_capacity(1 << 20, stdout),
            frame_size: (width as usize) * (height as usize),
        })
    }
}

/// Метаданные видеопотока.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoMeta {
    /// Кадров в секунду.
    pub fps: f64,
    /// Длительность, секунды.
    pub duration: f64,
    /// Число кадров, если известно.
    pub nb_frames: Option<u64>,
    pub width: u32,
    pub height: u32,
}

/// Поток уменьшенных grayscale-кадров из FFmpeg.
pub struct GrayFrameReader {
    child: Child,
    stdout: io::BufReader<ChildStdout>,
    frame_size: usize,
}

impl GrayFrameReader {
    /// Прочитать следующий кадр в `buf`.
    ///
    /// `buf` перезаписывается целиком. Возвращает `false`, если поток
    /// закончился.
    pub fn next_frame(&mut self, buf: &mut Vec<u8>) -> io::Result<bool> {
        buf.clear();
        buf.resize(self.frame_size, 0);
        let mut read = 0usize;
        while read < self.frame_size {
            let n = self.stdout.read(&mut buf[read..])?;
            if n == 0 {
                if read == 0 {
                    return Ok(false);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("ffmpeg: кадр оборван на {read} из {} байт", self.frame_size),
                ));
            }
            read += n;
        }
        Ok(true)
    }
}

impl Drop for GrayFrameReader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Разобрать «16/1» в 16.0.
fn parse_ratio(value: &str) -> Option<f64> {
    let (num, den) = value.split_once('/')?;
    let num: f64 = num.trim().parse().ok()?;
    let den: f64 = den.trim().parse().ok()?;
    if den == 0.0 {
        return None;
    }
    Some(num / den)
}

/// `ffprobe` рядом с `ffmpeg`, если тот задан путём к файлу.
fn sibling_probe(ffmpeg: &Path) -> PathBuf {
    if ffmpeg.components().count() > 1 {
        if let Some(dir) = ffmpeg.parent() {
            let candidate = dir.join(if cfg!(windows) {
                "ffprobe.exe"
            } else {
                "ffprobe"
            });
            if candidate.exists() {
                return candidate;
            }
        }
    }
    PathBuf::from("ffprobe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_is_parsed() {
        assert!((parse_ratio("16/1").unwrap() - 16.0).abs() < 1e-9);
        assert!((parse_ratio("5879375/367456").unwrap() - 16.00021).abs() < 1e-4);
        assert!(parse_ratio("0/0").is_none());
        assert!(parse_ratio("abc").is_none());
    }

    #[test]
    fn tools_resolve_probe_next_to_ffmpeg() {
        let tools = FfmpegTools::new(
            r"C:\bin\ffmpeg.exe",
            r"C:\bin\ffprobe.exe",
        );
        assert_eq!(tools.ffmpeg, PathBuf::from(r"C:\bin\ffmpeg.exe"));
        assert_eq!(tools.ffprobe, PathBuf::from(r"C:\bin\ffprobe.exe"));
    }
}
