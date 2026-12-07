//! Лёгкий AI-агент: корпоративные модели, крипто-конфигурация, слой `desc`.
//!
//! Требование: REQ-00014 (описания сцен). Агент не меняет локальные слои
//! пайплайна: детект сцен, кадры, OCR, ASR и диаризация работают без сети
//! (REQ-00011). Обращения к корпоративному шлюзу делает только слой
//! описаний — это внутренний периметр, а не внешний API.
//!
//! Состав модуля:
//!
//! - [`crypto`] — Fernet-расшифровка `crypto__<ENV>__<ciphertext>` (порт из
//!   vasyavig, совместим с Python `cryptography.fernet`);
//! - [`config`] — конфигурация моделей: `llm.models.<id>`, секреты — только
//!   крипто-токены, периметр данных проверяется до отправки;
//! - [`client`] — клиент OpenAI-совместимого `chat/completions`: текст и
//!   картинка, JSON-режим, разбор `reasoning_content` и ошибок LiteLLM;
//! - [`context`] — контекст проекта: термины, участники, тема;
//! - [`prompt`] — сборка системного и пользовательского промпта;
//! - [`desc`] — слой описаний: пересобираемый, без повторного дека, детекта
//!   и OCR.
//!
//! Ядро синхронное, поэтому HTTP-клиент блокирующий: вызов из асинхронного
//! контекста (команда Tauri) нужно делать через блокирующий пул.

pub mod client;
pub mod config;
pub mod context;
pub mod crypto;
pub mod desc;
pub mod prompt;

use std::fmt;

pub use client::{ChatClient, ChatOutcome, ImagePayload, ResolvedModel};
pub use config::{
    AgentConfig, AgentParams, Capabilities, DataScope, ModelConfig, RegionSettings,
};
pub use context::ProjectContext;
pub use desc::{DescStats, run_desc};

/// Ошибка агента — с разбором по причинам.
///
/// Разные причины важны по-разному: ошибка конфигурации — это новая
/// настройка, ошибка секрета — переменная окружения, ошибка сети — временная
/// недоступность шлюза. Пользователю показывается текст ошибки, поэтому он
/// должен быть понятным и не содержать секретов.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    /// Конфигурация неверна: нет модели, неверный `base_url`, plaintext-ключ.
    Config(String),
    /// Секрет не расшифрован: нет переменной окружения или ключ не тот.
    Crypto(String),
    /// Сеть недоступна: таймаут, отказ в соединении, слишком долгий ответ.
    Network(String),
    /// Провайдер ответил ошибкой.
    Provider(String),
    /// Ответ получен, но разобрать его нельзя: не-JSON, пустой `content`.
    Response(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentError::Config(msg) => write!(f, "конфигурация агента: {msg}"),
            AgentError::Crypto(msg) => write!(f, "секрет: {msg}"),
            AgentError::Network(msg) => write!(f, "сеть: {msg}"),
            AgentError::Provider(msg) => write!(f, "модель ответила ошибкой: {msg}"),
            AgentError::Response(msg) => write!(f, "ответ модели: {msg}"),
        }
    }
}

impl std::error::Error for AgentError {}

impl From<AgentError> for crate::PipelineError {
    fn from(error: AgentError) -> Self {
        match error {
            // Ошибки конфигурации и разбора ответа — некорректные данные,
            // сетевые — ввод-вывод.
            AgentError::Network(msg) => crate::PipelineError::Io(msg),
            other => crate::PipelineError::Invalid(other.to_string()),
        }
    }
}

impl From<std::io::Error> for AgentError {
    fn from(error: std::io::Error) -> Self {
        AgentError::Network(format!("файловая операция: {error}"))
    }
}
