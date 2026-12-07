//! Модельный путь распознавания фрагмента — REQ-00015.
//!
//! Используется, когда локального OCR не хватает: результат пустой или
//! уверенность ниже порога конфигурации. В модель уходит **кроп** выделения,
//! а не полный кадр (REQ-00015), и перед отправкой он ужимается до JPEG.
//!
//! Модель — корпоративная, из конфигурации агента (`agent.region.model`,
//! иначе `llm.default_model`); шлюз и секреты — те же, что у слоя описаний
//! сцен (задача 583).

use std::path::Path;

use asisay_video_format::Roi;

use super::prompt::{region_system_prompt, region_user_message};
use super::RegionParams;
use crate::agent::client::{encode_image_jpeg, ChatClient, ResolvedModel};
use crate::agent::config::{AgentConfig, AgentParams};
use crate::PipelineError;

/// Идентификатор движка в записи сцены: модель, дала текст.
pub const ENGINE_MODEL_PREFIX: &str = "qwen";

/// Распознать текст кропа моделью.
///
/// Кроп ужимается до JPEG заданной ширины и уходит в шлюз; из ответа
/// берётся поле `text`.
pub fn recognize_crop(
    client: &ChatClient,
    crop: &image::DynamicImage,
    params: &RegionParams,
    roi: &Roi,
) -> Result<(String, String), PipelineError> {
    let payload = encode_crop(crop, params)?;
    let user = region_user_message(roi);

    let outcome = client
        .chat(&region_system_prompt(), &user, Some(&payload))
        .map_err(|e| PipelineError::Invalid(e.to_string()))?;

    let text = super::prompt::parse_region_text(&outcome.content)
        .map_err(|e| PipelineError::Invalid(e.to_string()))?;
    Ok((text, client.model().model.clone()))
}

/// Подготовить клиента модели распознавания фрагмента.
///
/// Конфигурация ищется по тем же правилам, что у слоя описаний: явный путь →
/// переменная окружения → каталог результата → текущий каталог. Без
/// конфигурации модельный путь недоступен — локальный OCR при этом работает.
pub fn resolve_client(
    out: &Path,
    agent: &AgentParams,
) -> Result<Option<ChatClient>, PipelineError> {
    let Some(config) = load_config(out, agent)? else {
        // Конфигурации нет — модельный путь просто недоступен.
        return Ok(None);
    };
    let (id, model_config) = config
        .region_model()
        .map_err(|e| PipelineError::Invalid(e.to_string()))?;
    let resolved = ResolvedModel::resolve(id, model_config, config.agent.allow_external)
        .map_err(|e| PipelineError::Invalid(e.to_string()))?;
    let client = ChatClient::new(resolved).map_err(|e| PipelineError::Invalid(e.to_string()))?;
    Ok(Some(client))
}

/// Конфигурация агента для распознавания фрагмента.
///
/// `None` — конфигурации нет: локальный OCR работает, модельный путь
/// недоступен. Найденная, но неверная конфигурация — ошибка: опечатку в
/// файле молча проглатывать нельзя.
pub fn load_config(
    out: &Path,
    agent: &AgentParams,
) -> Result<Option<AgentConfig>, PipelineError> {
    let Some(config_path) = crate::agent::config::find_config(agent.config_path.as_deref(), Some(out))
    else {
        return Ok(None);
    };
    let config = AgentConfig::load(&config_path).map_err(|e| PipelineError::Invalid(e.to_string()))?;
    Ok(Some(config))
}

/// Ужать кроп до JPEG для отправки в модель.
fn encode_crop(
    crop: &image::DynamicImage,
    params: &RegionParams,
) -> Result<crate::agent::client::ImagePayload, PipelineError> {
    encode_image_jpeg(crop, params.crop_max_width, params.crop_jpeg_quality)
        .map_err(|e| PipelineError::Invalid(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_leaves_the_model_path_unavailable() {
        // Конфигурации нет вовсе: модельный путь недоступен, локальный OCR
        // при этом работает — это мягкое отключение, а не ошибка.
        let dir = std::env::temp_dir().join(format!("asisay-region-model-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let agent = AgentParams {
            config_path: None,
            context_path: None,
            only_missing: false,
        };
        let client = resolve_client(&dir, &agent).expect("путь к модели разрешён");
        assert!(client.is_none(), "без конфигурации модель недоступна");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_config_that_does_not_exist_is_an_error() {
        // Явный путь — это просьба владельца: молча переключиться на другой
        // файл нельзя, молча выключить модель — тоже.
        let dir = std::env::temp_dir().join(format!("asisay-region-model-b-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let agent = AgentParams {
            config_path: Some(dir.join("нет-такого.yaml")),
            context_path: None,
            only_missing: false,
        };
        let error = resolve_client(&dir, &agent).expect_err("явной конфигурации нет");
        assert!(
            error.to_string().contains("не удалось прочитать"),
            "в ошибке назван файл: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
