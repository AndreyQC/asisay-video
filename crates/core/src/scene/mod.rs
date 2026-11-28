//! Детект смысловых сцен (REQ-00004).
//!
//! Сравнение кадров по уменьшенному изображению (480×270) с
//! морфологической фильтрацией маски различия (эрозия 3×3) и подтверждением
//! по времени (≥ 0,5 с). Эталон сравнения — **последняя подтверждённая
//! сцена**, а не предыдущий кадр: иначе движение курсора даёт лавину
//! ложных смен.

use std::path::Path;

use asisay_video_format::Scene;

use crate::PipelineError;

/// Пороги детекта — рабочие числа из разбора прототипа §4.5.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectParams {
    /// Размер кадра для сравнения.
    pub frame_width: u32,
    pub frame_height: u32,
    /// Ядро эрозии маски различия.
    pub erode_kernel: u32,
    /// Минимальная площадь крупной компоненты (курсор сюда не попадает).
    pub min_component_px: u64,
    /// Порог новой сцены — доля изменившегося кадра.
    pub scene_threshold: f64,
    /// Подтверждение по времени — гистерезис.
    pub confirm_seconds: f64,
    /// Исключить ROI веб-камеры (угол кадра).
    pub exclude_camera_roi: bool,
}

impl Default for DetectParams {
    fn default() -> Self {
        Self {
            frame_width: 480,
            frame_height: 270,
            erode_kernel: 3,
            min_component_px: 650,
            scene_threshold: 0.015,
            confirm_seconds: 0.5,
            exclude_camera_roi: true,
        }
    }
}

/// Детект сцен видеозаписи.
///
/// Реализация: декод через FFmpeg (сырой видеопоток), математика — на
/// Rust; тяжёлые крейты и `ort`-совместимые модели добавляются позже.
pub fn detect(_video: &Path, _params: &DetectParams) -> Result<Vec<Scene>, PipelineError> {
    Err(PipelineError::NotImplemented("детект сцен (REQ-00004)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_params_match_analysis() {
        let p = DetectParams::default();
        assert_eq!((p.frame_width, p.frame_height), (480, 270));
        assert_eq!(p.erode_kernel, 3);
        assert_eq!(p.min_component_px, 650);
        assert!((p.scene_threshold - 0.015).abs() < 1e-9);
        assert!((p.confirm_seconds - 0.5).abs() < 1e-9);
        assert!(p.exclude_camera_roi);
    }
}
