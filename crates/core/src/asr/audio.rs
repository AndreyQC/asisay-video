//! Декод аудио для ASR: 16 кГц, моно, f32 PCM (REQ-00006).
//!
//! Декодирует тот же FFmpeg, что и слой сцен: лишних зависимостей в
//! рантайме нет (REQ-00003).

use std::path::Path;
use std::process::Stdio;

use crate::scene::FfmpegTools;
use crate::spawn;
use crate::PipelineError;

use super::SAMPLE_RATE;

/// Декодировать аудиодорожку видеозаписи в моно `f32` PCM 16 кГц.
///
/// FFmpeg отдаёт сырые семплы на stdout: `-ac 1` — моно, `-ar 16000` — частота
/// дискретизации, `-f f32le` — формат без заголовка.
pub fn decode(video: &Path, tools: &FfmpegTools) -> Result<Vec<f32>, PipelineError> {
    let output = spawn::command(&tools.ffmpeg)
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(video)
        .args([
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-ac",
            "1",
            "-ar",
            &SAMPLE_RATE.to_string(),
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| {
            PipelineError::Io(format!(
                "не удалось запустить ffmpeg ({}): {e}",
                tools.ffmpeg.display()
            ))
        })?;

    if !output.status.success() {
        return Err(PipelineError::Io(format!(
            "ffmpeg не декодировал аудио: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let bytes = output.stdout;
    if bytes.len() < 4 {
        return Err(PipelineError::Invalid(
            "в записи нет аудиодорожки — распознавать нечего".into(),
        ));
    }
    if bytes.len() % 4 != 0 {
        return Err(PipelineError::Invalid(format!(
            "аудио декодировано неравномерно: {} байт",
            bytes.len()
        )));
    }

    let samples: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    Ok(samples)
}
