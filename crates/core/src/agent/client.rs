//! Клиент OpenAI-совместимого endpoint'а `chat/completions`.
//!
//! Шлюз — корпоративный (LiteLLM). Обращения идут только из слоя описаний:
//! локальные слои пайплайна сеть не трогают (REQ-00011).
//!
//! Что здесь важно (проверено на живых ответах шлюза 01.12):
//!
//! - **кадр ужимается перед отправкой**: PNG 1080p — 1,8 МБ в среднем,
//!   в base64 это ~2,5 МБ на запрос; в модель уходит JPEG заданной ширины;
//! - **qwen36 — reasoning-модель**: в ответе есть `reasoning_content`, и при
//!   малом `max_tokens` поле `content` приходит пустым — это отличается от
//!   ошибки и сообщается отдельно;
//! - **тело ошибок LiteLLM** — `{"error": {"message": …}}`: показывается
//!   сообщение, а не сырой JSON;
//! - **периметр проверяется до отправки**: `external` запрещён, пока
//!   в конфигурации не включён `agent.allow_external`.
//!
//! Ядро пайплайна синхронное, поэтому клиент блокирующий.

use std::path::Path;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{Value, json};

use super::config::{DataScope, ModelConfig};
use super::crypto;
use super::AgentError;

/// Таймаут установки соединения, с.
const CONNECT_TIMEOUT_SECS: u64 = 10;

/// Границы таймаута запроса, мс.
const MIN_TIMEOUT_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

/// Таймаут по умолчанию, мс.
const DEFAULT_TIMEOUT_MS: u64 = 180_000;

/// Бюджет ответа по умолчанию — с запасом на рассуждение reasoning-модели.
const DEFAULT_MAX_TOKENS: u32 = 4096;

/// Предел размера тела ответа: 4 МБ.
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Предел размера тела ошибки в сообщении: 4 КБ.
const MAX_ERROR_BODY: usize = 4 * 1024;

/// Модель с разрешёнными секретами и параметрами запроса.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedModel {
    /// Идентификатор модели в конфигурации.
    pub id: String,
    /// Человекочитаемое имя.
    pub label: String,
    /// Адрес шлюза (расшифрованный).
    pub base_url: String,
    /// Ключ доступа (расшифрованный).
    pub api_key: String,
    /// Идентификатор модели у провайдера.
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub timeout_ms: u64,
    pub json_mode: bool,
    pub vision: bool,
    pub data_scope: DataScope,
}

impl ResolvedModel {
    /// Расшифровать секреты и проверить параметры модели.
    ///
    /// Секреты в ошибках не показываются: в сообщении — только идентификатор
    /// модели и причина.
    pub fn resolve(
        id: &str,
        config: &ModelConfig,
        allow_external: bool,
    ) -> Result<Self, AgentError> {
        if config.data_scope == DataScope::External && !allow_external {
            return Err(AgentError::Config(format!(
                "модель {id}: периметр external запрещён — \
                 включите agent.allow_external в конфигурации, если это нужно"
            )));
        }
        let base_url = crypto::resolve_value(&config.base_url)
            .map_err(|e| AgentError::Config(format!("модель {id}: base_url: {e}")))?;
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(AgentError::Config(format!(
                "модель {id}: base_url должен начинаться с http:// или https://"
            )));
        }
        let api_key = crypto::resolve_value(&config.api_key)
            .map_err(|e| AgentError::Config(format!("модель {id}: api_key: {e}")))?;

        Ok(Self {
            id: id.to_string(),
            label: config.label.clone(),
            base_url,
            api_key,
            model: config.model.clone(),
            temperature: config.temperature.unwrap_or(0.0),
            max_tokens: config.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            timeout_ms: config
                .timeout_ms
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS),
            json_mode: config.capabilities.json_mode,
            vision: config.capabilities.vision,
            data_scope: config.data_scope,
        })
    }
}

/// Картинка для запроса: data-URL с ужатым JPEG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePayload {
    /// `data:image/jpeg;base64,…`
    pub data_url: String,
    /// Размер JPEG в байтах — для отчёта о payload.
    pub bytes: usize,
}

/// Ответ модели.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatOutcome {
    /// Текст ответа (`content`).
    pub content: String,
    /// Рассуждение модели (`reasoning_content`) — может быть пустым.
    pub reasoning: String,
    /// Модель, которая ответила.
    pub model: String,
}

/// Клиент чат-совместимого endpoint'а.
#[derive(Debug)]
pub struct ChatClient {
    http: reqwest::blocking::Client,
    model: ResolvedModel,
}

impl ChatClient {
    /// Поднять клиента для модели.
    pub fn new(model: ResolvedModel) -> Result<Self, AgentError> {
        let timeout = Duration::from_millis(model.timeout_ms);
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
            .timeout(timeout)
            .build()
            .map_err(|e| AgentError::Network(format!("не удалось создать HTTP-клиент: {e}")))?;
        Ok(Self { http, model })
    }

    /// Модель, с которой работает клиент.
    pub fn model(&self) -> &ResolvedModel {
        &self.model
    }

    /// Запрос к модели: текст или текст с картинкой.
    ///
    /// Без картинки сообщение пользователя — строка; с картинкой — массив
    /// частей (text + image_url), как ждёт LiteLLM.
    pub fn chat(
        &self,
        system: &str,
        user: &str,
        image: Option<&ImagePayload>,
    ) -> Result<ChatOutcome, AgentError> {
        if image.is_some() && !self.model.vision {
            return Err(AgentError::Config(format!(
                "модель {} не умеет понимать картинки",
                self.model.model
            )));
        }
        let url = chat_url(&self.model.base_url)?;
        let body = self.build_body(system, user, image);

        let mut request = self
            .http
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if !self.model.api_key.is_empty() {
            request = request.bearer_auth(&self.model.api_key);
        }

        let response = request
            .json(&body)
            .send()
            .map_err(|e| classify_network_error(&e, self.model.timeout_ms))?;

        let status = response.status();
        let bytes = response
            .bytes()
            .map_err(|e| AgentError::Network(format!("чтение ответа: {e}")))?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_ERROR_BODY)]);
            return Err(AgentError::Provider(format!(
                "HTTP {status}: {}",
                parse_error_message(&text)
            )));
        }
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(AgentError::Response(format!(
                "ответ модели больше предела в {} МБ",
                MAX_RESPONSE_BYTES / (1024 * 1024)
            )));
        }
        parse_chat_response(&String::from_utf8_lossy(&bytes))
    }

    /// Тело запроса.
    fn build_body(
        &self,
        system: &str,
        user: &str,
        image: Option<&ImagePayload>,
    ) -> Value {
        let user_content = match image {
            Some(image) => json!([
                {"type": "text", "text": user},
                {"type": "image_url", "image_url": {"url": image.data_url}},
            ]),
            None => json!(user),
        };
        let mut body = json!({
            "model": self.model.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user_content},
            ],
            "temperature": self.model.temperature,
            "max_tokens": self.model.max_tokens,
        });
        if self.model.json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        body
    }
}

/// Адрес `chat/completions`; база — http(s) без query и fragment.
fn chat_url(base_url: &str) -> Result<String, AgentError> {
    let base = base_url.trim();
    if base.is_empty() {
        return Err(AgentError::Config("пустой base_url модели".into()));
    }
    if base.contains(char::is_whitespace) || base.contains('?') || base.contains('#') {
        return Err(AgentError::Config(
            "base_url не должен содержать пробелы, query или fragment".into(),
        ));
    }
    let lower = base.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(AgentError::Config(
            "base_url должен начинаться с http:// или https://".into(),
        ));
    }
    Ok(format!("{}/chat/completions", base.trim_end_matches('/')))
}

/// Разобрать ответ шлюза.
///
/// Различаются три случая: обычный ответ, ответ с рассуждением и пустой
/// `content` (бюджет ушёл в рассуждение — это не ошибка запроса, но и не
/// описание).
pub fn parse_chat_response(body: &str) -> Result<ChatOutcome, AgentError> {
    let json: Value = serde_json::from_str(body)
        .map_err(|e| AgentError::Response(format!("ответ не JSON: {e}")))?;
    let choice = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| AgentError::Response("в ответе нет choices".into()))?;
    let message = choice
        .get("message")
        .ok_or_else(|| AgentError::Response("в ответе нет message".into()))?;

    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let reasoning = message
        .get("reasoning_content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if content.is_empty() {
        if reasoning.is_empty() {
            return Err(AgentError::Response("модель вернула пустой ответ".into()));
        }
        return Err(AgentError::Response(format!(
            "модель вернула пустой ответ: бюджет max_tokens израсходован на рассуждение \
             ({} символов reasoning) — увеличьте max_tokens",
            reasoning.len()
        )));
    }

    let model = json
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_else(|| self_model_placeholder())
        .to_string();

    Ok(ChatOutcome {
        content,
        reasoning,
        model,
    })
}

/// Заглушка модели, если провайдер не вернул её имя.
fn self_model_placeholder() -> &'static str {
    "unknown"
}

/// Сообщение об ошибке из тела LiteLLM: `{"error": {"message": …}}`.
pub fn parse_error_message(body: &str) -> String {
    let trimmed = body.trim();
    if let Ok(json) = serde_json::from_str::<Value>(trimmed) {
        if let Some(message) = json
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
        {
            return message.trim().to_string();
        }
        if let Some(message) = json.get("message").and_then(Value::as_str) {
            return message.trim().to_string();
        }
    }
    trimmed.to_string()
}

/// Ошибка сети — с понятным текстом для пользователя.
fn classify_network_error(error: &reqwest::Error, timeout_ms: u64) -> AgentError {
    if error.is_timeout() {
        AgentError::Network(format!(
            "таймаут запроса к модели ({} с)",
            timeout_ms / 1000
        ))
    } else if error.is_connect() {
        AgentError::Network("не удалось подключиться к шлюзу модели".into())
    } else if error.is_decode() {
        AgentError::Response(format!("не удалось разобрать ответ: {error}"))
    } else {
        AgentError::Network(format!("запрос к модели не прошёл: {error}"))
    }
}

/// Прочитать кадр и подготовить его к отправке: JPEG ограниченной ширины.
///
/// Кадр 1080p в PNG — до 3 МБ; в base64 это ~2,5 МБ на запрос, поэтому
/// перед отправкой кадр ужимается.
pub fn encode_frame_jpeg(
    path: &Path,
    max_width: u32,
    quality: u8,
) -> Result<ImagePayload, AgentError> {
    let image = image::open(path)
        .map_err(|e| AgentError::Network(format!("чтение кадра {}: {e}", path.display())))?;
    encode_image_jpeg(&image, max_width, quality)
}

/// Подготовить к отправке готовое изображение: JPEG ограниченной ширины.
///
/// Отдельная функция для выделенного фрагмента кадра (REQ-00015): там в
/// модель уходит кроп, а не файл кадра.
pub fn encode_image_jpeg(
    image: &image::DynamicImage,
    max_width: u32,
    quality: u8,
) -> Result<ImagePayload, AgentError> {
    let resized = if max_width > 0 && image.width() > max_width {
        // Пропорции сохраняются: высота считается от ширины.
        let ratio = max_width as f32 / image.width() as f32;
        let height = ((image.height() as f32 * ratio).round() as u32).max(1);
        image.resize(max_width, height, image::imageops::FilterType::Lanczos3)
    } else {
        image.clone()
    };

    let mut buffer = Vec::new();
    let quality = quality.clamp(1, 100);
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
        std::io::Cursor::new(&mut buffer),
        quality,
    );
    encoder
        .encode_image(&resized)
        .map_err(|e| AgentError::Network(format!("кодирование кадра в JPEG: {e}")))?;

    let encoded = BASE64.encode(&buffer);
    Ok(ImagePayload {
        data_url: format!("data:image/jpeg;base64,{encoded}"),
        bytes: buffer.len(),
    })
}

/// Возможности модели — переиспользуются конфигурацией.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::config::Capabilities;

    fn model_config() -> ModelConfig {
        ModelConfig {
            label: "Qwen3.6 35B-A3B FP8".into(),
            base_url: "crypto__ENV_TEST__ct".into(),
            model: "qwen36:35b-a3b-fp8".into(),
            api_key: "crypto__ENV_TEST__ct".into(),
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

    #[test]
    fn builds_chat_url() {
        assert_eq!(
            chat_url("https://llm.example/v1").unwrap(),
            "https://llm.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url("https://llm.example/v1/").unwrap(),
            "https://llm.example/v1/chat/completions"
        );
        assert!(chat_url("ftp://llm.example/v1").is_err());
        assert!(chat_url("https://llm.example/v1?x=1").is_err());
        assert!(chat_url("").is_err());
    }

    #[test]
    fn parses_normal_answer() {
        let body = r#"{"model":"qwen36:35b-a3b-fp8","choices":[{"message":{"content":"Слайд с графиком","reasoning_content":"смотрю на кадр"}}]}"#;
        let outcome = parse_chat_response(body).expect("ответ разобран");
        assert_eq!(outcome.content, "Слайд с графиком");
        assert_eq!(outcome.reasoning, "смотрю на кадр");
        assert_eq!(outcome.model, "qwen36:35b-a3b-fp8");
    }

    #[test]
    fn empty_content_with_reasoning_is_reported_separately() {
        let body = r#"{"choices":[{"message":{"content":"","reasoning_content":"долгое рассуждение"}}]}"#;
        let error = parse_chat_response(body).expect_err("пустой content");
        let text = error.to_string();
        assert!(text.contains("max_tokens"), "подсказка про бюджет: {text}");
    }

    #[test]
    fn empty_answer_without_reasoning_is_reported() {
        let body = r#"{"choices":[{"message":{"content":""}}]}"#;
        let error = parse_chat_response(body).expect_err("пустой ответ");
        assert!(error.to_string().contains("пустой"));
    }

    #[test]
    fn non_json_answer_is_reported() {
        let error = parse_chat_response("не json").expect_err("не JSON");
        assert!(error.to_string().contains("не JSON"));
    }

    #[test]
    fn extracts_litellm_error_message() {
        let body = r#"{"error":{"message":"minimax-m2 is not a multimodal model","type":"bad_request"}}"#;
        assert_eq!(
            parse_error_message(body),
            "minimax-m2 is not a multimodal model"
        );
        assert_eq!(parse_error_message("plain error"), "plain error");
    }

    #[test]
    fn external_scope_is_blocked_by_default() {
        let mut config = model_config();
        config.data_scope = DataScope::External;
        let error = ResolvedModel::resolve("qwen", &config, false).expect_err("external запрещён");
        assert!(error.to_string().contains("external"));

        let allowed = ResolvedModel::resolve("qwen", &config, true);
        assert!(allowed.is_err(), "без ключа расшифровка не проходит");
    }

    #[test]
    fn frame_is_compressed_to_jpeg() {
        let path = std::env::temp_dir().join(format!("asisay-frame-{}.png", std::process::id()));
        let image = image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 30]));
        image.save(&path).expect("кадр записан");

        let payload = encode_frame_jpeg(&path, 32, 70).expect("кадр ужат");
        assert!(payload.data_url.starts_with("data:image/jpeg;base64,"));
        assert!(payload.bytes > 0);
        let _ = std::fs::remove_file(&path);
    }
}
