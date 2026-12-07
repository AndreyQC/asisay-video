//! Конфигурация моделей агента — `asisay-video.yaml`.
//!
//! Схема — по образцу `vasyavig`, с двумя добавлениями под REQ-00014:
//! `capabilities.vision` (модель понимает картинки) и секция `agent` —
//! контекст проекта, промпты и параметры отправки кадра.
//!
//! Секреты в конфигурации не хранятся: `base_url` и `api_key` — только
//! `crypto__<ENV>__<ciphertext>`. Ключ лежит в переменной окружения, имя
//! которой записано в самом токене.
//!
//! Пример:
//!
//! ```yaml
//! llm:
//!   default_model: qwen36-vision
//!   models:
//!     qwen36-vision:
//!       label: "Qwen3.6 35B-A3B FP8"
//!       base_url: "crypto__ENVOS_CRYPTO_04__<шифрованный адрес>"
//!       model: "qwen36:35b-a3b-fp8"
//!       api_key: "crypto__ENVOS_CRYPTO_04__<шифрованный ключ>"
//!       temperature: 0
//!       max_tokens: 4096
//!       context_limit: 128000
//!       timeout_ms: 180000
//!       capabilities: { streaming: true, json_mode: true, vision: true }
//!       data_scope: perimeter
//! agent:
//!   context:
//!     path: "project.yaml"
//!     utterance_window_s: 60
//!   desc:
//!     frame_max_width: 1280
//!     frame_jpeg_quality: 80
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::AgentError;

/// Имя файла конфигурации по умолчанию.
pub const CONFIG_FILE_NAME: &str = "asisay-video.yaml";

/// Переменная окружения с путём к конфигурации.
pub const CONFIG_PATH_ENV: &str = "ASISAY_AGENT_CONFIG";

/// Конфигурация агента целиком.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub agent: AgentSettings,
}

/// Секция `llm` — модели и шлюз.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LlmConfig {
    /// Модель по умолчанию: описание сцен и текстовые задачи.
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub models: BTreeMap<String, ModelConfig>,
}

/// Описание одной модели.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelConfig {
    /// Человекочитаемое имя модели.
    pub label: String,
    /// Адрес шлюза: `http(s)://…` или крипто-токен.
    pub base_url: String,
    /// Идентификатор модели у провайдера.
    pub model: String,
    /// Ключ доступа: только крипто-токен (пусто — без авторизации).
    #[serde(default)]
    pub api_key: String,
    /// Температура: 0 — воспроизводимый результат (REQ-00014).
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Бюджет ответа. У reasoning-моделей часть бюджета уходит в
    /// `reasoning_content` — запас обязателен.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Предел контекста модели, токенов.
    #[serde(default)]
    pub context_limit: Option<u32>,
    /// Таймаут запроса, мс.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub capabilities: Capabilities,
    /// Периметр данных: куда уходят запросы.
    #[serde(default)]
    pub data_scope: DataScope,
}

/// Возможности модели.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Стриминг ответа.
    #[serde(default)]
    pub streaming: bool,
    /// Режим JSON: `response_format: {type: "json_object"}`.
    #[serde(default)]
    pub json_mode: bool,
    /// Модель понимает картинки.
    #[serde(default)]
    pub vision: bool,
}

/// Периметр данных: куда уходят запросы к модели.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DataScope {
    /// Корпоративный периметр — можно.
    #[default]
    Perimeter,
    /// Локальный контур — можно.
    Local,
    /// Внешний интернет — запрещён по умолчанию.
    External,
}

impl DataScope {
    /// Текстовое имя периметра — для сообщений и метаданных.
    pub fn as_str(self) -> &'static str {
        match self {
            DataScope::Perimeter => "perimeter",
            DataScope::Local => "local",
            DataScope::External => "external",
        }
    }
}

/// Секция `agent` — контекст, промпты и параметры слоя описаний.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSettings {
    #[serde(default)]
    pub context: ContextSettings,
    #[serde(default)]
    pub desc: DescSettings,
    /// Настройки ручного распознавания фрагмента кадра (REQ-00015).
    #[serde(default)]
    pub region: RegionSettings,
    /// Разрешить отправку данных во внешний интернет. По умолчанию — нет:
    /// корпоративный периметр не внешний API (REQ-00011, REQ-00014).
    #[serde(default)]
    pub allow_external: bool,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            context: ContextSettings::default(),
            desc: DescSettings::default(),
            region: RegionSettings::default(),
            allow_external: false,
        }
    }
}

/// Настройки распознавания текста в выделенном фрагменте (REQ-00015).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionSettings {
    /// Модель для усиления (id из `llm.models`). Не задана — `llm.default_model`.
    #[serde(default)]
    pub model: Option<String>,
    /// Порог сомнения: уверенность локального OCR ниже — зовётся модель.
    #[serde(default)]
    pub min_confidence: f32,
    /// Ширина кропа перед отправкой в модель, пикселей (0 — не ужимать).
    #[serde(default)]
    pub crop_max_width: u32,
    /// Качество JPEG кропа: 1…100.
    #[serde(default)]
    pub crop_jpeg_quality: u8,
}

impl Default for RegionSettings {
    fn default() -> Self {
        Self {
            model: None,
            min_confidence: 0.7,
            crop_max_width: 1280,
            crop_jpeg_quality: 80,
        }
    }
}

/// Настройки контекста проекта.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSettings {
    /// Файл контекста: термины, участники, тема. Относительный путь
    /// считается от каталога конфигурации.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Окно реплик вокруг сцены, секунд: контекст для описания.
    #[serde(default)]
    pub utterance_window_s: u32,
    /// Файл системного промпта (`.md`). Не задан — встроенный.
    #[serde(default)]
    pub system_prompt_path: Option<PathBuf>,
    /// Файл шаблона пользовательского сообщения. Не задан — встроенный.
    #[serde(default)]
    pub user_template_path: Option<PathBuf>,
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            path: None,
            utterance_window_s: 60,
            system_prompt_path: None,
            user_template_path: None,
        }
    }
}

/// Настройки слоя описаний.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescSettings {
    /// Модель описаний (id из `llm.models`). Не задана — `llm.default_model`.
    #[serde(default)]
    pub model: Option<String>,
    /// Ширина кадра перед отправкой, пикселей. 0 — не ужимать.
    #[serde(default)]
    pub frame_max_width: u32,
    /// Качество JPEG кадра: 1…100.
    #[serde(default)]
    pub frame_jpeg_quality: u8,
}

impl Default for DescSettings {
    fn default() -> Self {
        Self {
            model: None,
            frame_max_width: 1280,
            frame_jpeg_quality: 80,
        }
    }
}

/// Параметры агента для прогона пайплайна.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentParams {
    /// Явный путь к конфигурации (иначе — поиск по умолчанию).
    pub config_path: Option<PathBuf>,
    /// Явный путь к файлу контекста (иначе — из конфигурации).
    pub context_path: Option<PathBuf>,
    /// Описывать только сцены без описания: продолжение после сбоя.
    pub only_missing: bool,
}

impl AgentConfig {
    /// Прочитать конфигурацию из файла.
    pub fn load(path: &Path) -> Result<Self, AgentError> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            AgentError::Config(format!("не удалось прочитать {}: {e}", path.display()))
        })?;
        let config: Self = serde_yaml::from_str(&content).map_err(|e| {
            AgentError::Config(format!("не разобран {}: {e}", path.display()))
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Проверить конфигурацию: обязательные поля и формат секретов.
    pub fn validate(&self) -> Result<(), AgentError> {
        if self.llm.models.is_empty() {
            return Err(AgentError::Config(
                "не заданы модели: секция llm.models пуста".into(),
            ));
        }
        for (id, model) in &self.llm.models {
            if model.label.trim().is_empty() {
                return Err(AgentError::Config(format!("модель {id}: пустое имя")));
            }
            if model.model.trim().is_empty() {
                return Err(AgentError::Config(format!("модель {id}: пустой model")));
            }
            let base = model.base_url.trim();
            if base.is_empty() {
                return Err(AgentError::Config(format!("модель {id}: пустой base_url")));
            }
            if !super::crypto::is_crypto_token(base)
                && !(base.starts_with("http://") || base.starts_with("https://"))
            {
                return Err(AgentError::Config(format!(
                    "модель {id}: base_url должен быть http(s)://… или crypto-токеном"
                )));
            }
            // Ключ в конфигурации — только крипто-токен: текстовый ключ в
            // файле означает утечку.
            let key = model.api_key.trim();
            if !key.is_empty() && !super::crypto::is_crypto_token(key) {
                return Err(AgentError::Config(format!(
                    "модель {id}: api_key должен быть crypto-токеном (crypto__<ENV>__…), \
                     текстовый ключ в конфигурации недопустим"
                )));
            }
        }
        if !self.llm.default_model.trim().is_empty()
            && !self.llm.models.contains_key(&self.llm.default_model)
        {
            return Err(AgentError::Config(format!(
                "llm.default_model = {}: такой модели нет в llm.models",
                self.llm.default_model
            )));
        }
        if self.agent.desc.frame_jpeg_quality == 0
            || self.agent.desc.frame_jpeg_quality > 100
        {
            return Err(AgentError::Config(
                "agent.desc.frame_jpeg_quality должен быть от 1 до 100".into(),
            ));
        }
        if !(0.0..=1.0).contains(&self.agent.region.min_confidence) {
            return Err(AgentError::Config(
                "agent.region.min_confidence должен быть от 0 до 1".into(),
            ));
        }
        if self.agent.region.crop_jpeg_quality == 0 || self.agent.region.crop_jpeg_quality > 100 {
            return Err(AgentError::Config(
                "agent.region.crop_jpeg_quality должен быть от 1 до 100".into(),
            ));
        }
        Ok(())
    }

    /// Модель по идентификатору.
    pub fn model(&self, id: &str) -> Result<&ModelConfig, AgentError> {
        self.llm
            .models
            .get(id)
            .ok_or_else(|| AgentError::Config(format!("модель {id} не задана в конфигурации")))
    }

    /// Модель описаний сцен: `agent.desc.model`, иначе `llm.default_model`.
    ///
    /// У модели описаний должно быть включено понимание картинок.
    pub fn desc_model(&self) -> Result<(&str, &ModelConfig), AgentError> {
        let id: &str = match self
            .agent
            .desc
            .model
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(id) => id,
            None => self.llm.default_model.trim(),
        };
        if id.is_empty() {
            return Err(AgentError::Config(
                "не задана модель описаний: agent.desc.model или llm.default_model".into(),
            ));
        }
        let model = self.model(id)?;
        if !model.capabilities.vision {
            return Err(AgentError::Config(format!(
                "модель {id} не умеет понимать картинки: включите capabilities.vision"
            )));
        }
        Ok((id, model))
    }

    /// Модель распознавания фрагмента: `agent.region.model`, иначе
    /// `llm.default_model`.
    ///
    /// Как и у описаний, модели нужно понимание картинок: в неё уходит
    /// кроп выделения (REQ-00015).
    pub fn region_model(&self) -> Result<(&str, &ModelConfig), AgentError> {
        let id: &str = match self
            .agent
            .region
            .model
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(id) => id,
            None => self.llm.default_model.trim(),
        };
        if id.is_empty() {
            return Err(AgentError::Config(
                "не задана модель распознавания фрагмента: agent.region.model \
                 или llm.default_model"
                    .into(),
            ));
        }
        let model = self.model(id)?;
        if !model.capabilities.vision {
            return Err(AgentError::Config(format!(
                "модель {id} не умеет понимать картинки: включите capabilities.vision"
            )));
        }
        Ok((id, model))
    }

    /// Параметры распознавания фрагмента — из секции `agent.region`.
    ///
    /// Без конфигурации действуют значения по умолчанию: порог сомнения
    /// 0,7, ширина кропа 1280 px, качество JPEG 80 (REQ-00015).
    pub fn region_params(&self) -> crate::region::RegionParams {
        crate::region::RegionParams {
            min_confidence: self.agent.region.min_confidence,
            crop_max_width: self.agent.region.crop_max_width,
            crop_jpeg_quality: self.agent.region.crop_jpeg_quality,
        }
    }
}

/// Найти файл конфигурации: явный путь → переменная окружения → каталог
/// результата → текущий каталог.
pub fn find_config(explicit: Option<&Path>, out: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    if let Some(path) = std::env::var_os(CONFIG_PATH_ENV) {
        return Some(PathBuf::from(path));
    }
    if let Some(out) = out {
        let candidate = out.join(CONFIG_FILE_NAME);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    let candidate = PathBuf::from(CONFIG_FILE_NAME);
    if candidate.exists() {
        return Some(candidate);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_config(label: &str, base_url: &str, api_key: &str) -> ModelConfig {
        ModelConfig {
            label: label.into(),
            base_url: base_url.into(),
            model: "some-model".into(),
            api_key: api_key.into(),
            temperature: Some(0.0),
            max_tokens: Some(4096),
            context_limit: Some(128_000),
            timeout_ms: Some(180_000),
            capabilities: Capabilities {
                streaming: true,
                json_mode: true,
                vision: true,
            },
            data_scope: DataScope::Perimeter,
        }
    }

    fn config() -> AgentConfig {
        let mut models = BTreeMap::new();
        models.insert(
            "vision".to_string(),
            model_config("Qwen", "crypto__ENVOS_CRYPTO_04__ct", "crypto__ENVOS_CRYPTO_04__ct"),
        );
        AgentConfig {
            llm: LlmConfig {
                default_model: "vision".into(),
                models,
            },
            agent: AgentSettings::default(),
        }
    }

    #[test]
    fn accepts_crypto_tokens() {
        config().validate().expect("конфигурация корректна");
    }

    #[test]
    fn rejects_plaintext_api_key() {
        let mut config = config();
        config
            .llm
            .models
            .get_mut("vision")
            .expect("модель есть")
            .api_key = "sk-live-secret".into();
        let error = config.validate().expect_err("plaintext-ключ недопустим");
        assert!(error.to_string().contains("crypto"));
    }

    #[test]
    fn rejects_bad_base_url() {
        let mut config = config();
        config
            .llm
            .models
            .get_mut("vision")
            .expect("модель есть")
            .base_url = "ftp://example/v1".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn rejects_unknown_default_model() {
        let mut config = config();
        config.llm.default_model = "нет-такой".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn desc_model_requires_vision() {
        let mut config = config();
        config
            .llm
            .models
            .get_mut("vision")
            .expect("модель есть")
            .capabilities
            .vision = false;
        let error = config.desc_model().expect_err("vision обязателен");
        assert!(error.to_string().contains("vision"));
    }

    #[test]
    fn parses_yaml_config() {
        let yaml = r#"
llm:
  default_model: qwen36-vision
  models:
    qwen36-vision:
      label: "Qwen3.6 35B-A3B FP8"
      base_url: "crypto__ENVOS_CRYPTO_04__ct"
      model: "qwen36:35b-a3b-fp8"
      api_key: "crypto__ENVOS_CRYPTO_04__ct"
      temperature: 0
      max_tokens: 4096
      context_limit: 128000
      timeout_ms: 180000
      capabilities:
        streaming: true
        json_mode: true
        vision: true
      data_scope: perimeter
agent:
  context:
    path: "project.yaml"
    utterance_window_s: 60
  desc:
    frame_max_width: 1280
    frame_jpeg_quality: 80
"#;
        let config: AgentConfig = serde_yaml::from_str(yaml).expect("YAML разобран");
        config.validate().expect("конфигурация корректна");
        assert_eq!(config.agent.context.utterance_window_s, 60);
        assert_eq!(config.agent.desc.frame_max_width, 1280);
        let (id, model) = config.desc_model().expect("модель описаний");
        assert_eq!(id, "qwen36-vision");
        assert_eq!(model.model, "qwen36:35b-a3b-fp8");
        assert_eq!(model.data_scope, DataScope::Perimeter);
    }
}
