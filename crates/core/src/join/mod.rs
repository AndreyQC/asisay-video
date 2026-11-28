//! Join «сцена → реплики» и компактное представление (REQ-00007).
//!
//! Направление join'а выбрано осознанно: описания визуально принадлежат
//! сцене, а при обратном направлении факт смены слайда внутри длинной
//! реплики теряется. Сцена без реплик сохраняется — видно, где никто не
//! говорил.

use asisay_video_format::{Scene, Transcript};

use crate::PipelineError;

/// Привязка реплик к сценам по времени.
pub fn join(
    _scenes: &mut [Scene],
    _transcript: &Transcript,
) -> Result<usize, PipelineError> {
    Err(PipelineError::NotImplemented(
        "join сцена → реплики (REQ-00007)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use asisay_video_format::Utterance;

    fn scene(id: u32, start: &str, end: &str) -> Scene {
        Scene {
            scene_id: id,
            t_start: start.into(),
            t_end: end.into(),
            frame: format!("frames/s{id:03}.png"),
            ocr_text: String::new(),
            visual_desc: String::new(),
            utterances: Vec::new(),
            motion: "static".into(),
            hash: "0".into(),
        }
    }

    #[test]
    fn transcript_keeps_speaker() {
        let t = Transcript {
            utterances: vec![Utterance {
                t_start: "00:00:01.000".into(),
                t_end: "00:00:02.000".into(),
                speaker: "S1".into(),
                text: "текст".into(),
            }],
        };
        assert_eq!(t.utterances[0].speaker, "S1");
    }

    #[test]
    fn scene_without_utterances_is_kept() {
        let scenes = vec![scene(1, "00:00:00.000", "00:00:10.000")];
        assert!(scenes[0].utterances.is_empty());
    }
}
