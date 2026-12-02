//! Промпты описания сцены.
//!
//! Системный промпт — по образцу `transcript-optimizer`: тело промпта лежит
//! в отдельном `.md`-файле и читается перед запуском (`system_prompt_path`).
//! Если файл не задан — используется встроенный промпт.
//!
//! Пользовательское сообщение — шаблон с плейсолдером `{scene}`: в него
//! подставляется блок про сцену (кадр, OCR, таймкод, реплики вокруг).
//!
//! Модель отвечает строго JSON: `{"description": "…"}`. Разбор — строгий:
//! не-JSON или ответ без поля `description` — явная ошибка, а не пустое
//! описание (REQ-00014).

use serde_json::Value;

use super::context::ProjectContext;
use super::AgentError;

/// Плейсолдер сцены в пользовательском шаблоне.
pub const SCENE_PLACEHOLDER: &str = "{scene}";

/// Встроенный системный промпт.
pub const DEFAULT_SYSTEM_PROMPT: &str = "\
Ты — ассистент, который описывает, что показано на кадре видеозаписи.

Задача: по изображению кадра и, если есть, распознанному тексту и репликам
рядом, кратко описать визуальный смысл кадра: что на нём изображено
(слайд, схема, график, демонстрация, интерфейс, таблица, пустой экран …),
что именно показано и что на экране выделено.

Правила:
- отвечай на русском языке, кратко, одним-двумя предложениями;
- не выдумывай то, чего не видно: если по кадру ничего не понятно, так и
  скажи;
- текст с кадра, уже распознанный OCR, не переписывай — описывай смысл;
- если в сообщении есть справочник терминов проекта, используй канонические
  написания из него;
- ответ строго в JSON, без текста вокруг: {\"description\": \"<описание>\"}";

/// Встроенный шаблон пользовательского сообщения.
pub const DEFAULT_USER_TEMPLATE: &str = "\
{scene}

Опиши, что показано на кадре этой сцены.";

/// Блок сцены для подстановки в шаблон.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScenePrompt {
    pub scene_id: u32,
    pub time_range: String,
    pub ocr_text: String,
    pub utterances: String,
}

/// Прочитать системный промпт: файл из конфигурации или встроенный.
pub fn system_prompt(path: Option<&std::path::Path>) -> Result<String, AgentError> {
    match path {
        Some(path) => {
            let content = std::fs::read_to_string(path).map_err(|e| {
                AgentError::Config(format!(
                    "не удалось прочитать системный промпт {}: {e}",
                    path.display()
                ))
            })?;
            if content.trim().is_empty() {
                return Err(AgentError::Config(format!(
                    "системный промпт {} пуст",
                    path.display()
                )));
            }
            Ok(content)
        }
        None => Ok(DEFAULT_SYSTEM_PROMPT.to_string()),
    }
}

/// Прочитать шаблон пользовательского сообщения: файл или встроенный.
pub fn user_template(path: Option<&std::path::Path>) -> Result<String, AgentError> {
    match path {
        Some(path) => {
            let content = std::fs::read_to_string(path).map_err(|e| {
                AgentError::Config(format!(
                    "не удалось прочитать шаблон сообщения {}: {e}",
                    path.display()
                ))
            })?;
            if !content.contains(SCENE_PLACEHOLDER) {
                return Err(AgentError::Config(format!(
                    "в шаблоне {} нет плейсолдера {SCENE_PLACEHOLDER}",
                    path.display()
                )));
            }
            Ok(content)
        }
        None => Ok(DEFAULT_USER_TEMPLATE.to_string()),
    }
}

/// Системный промпт с подмешанным контекстом проекта.
pub fn system_prompt_with_context(
    path: Option<&std::path::Path>,
    context: &ProjectContext,
) -> Result<String, AgentError> {
    let mut prompt = system_prompt(path)?;
    let reference = context.compact_reference();
    if !reference.trim().is_empty() {
        prompt.push_str("\n\nСправочник по этой записи (используй канонические написания):\n");
        prompt.push_str(&reference);
    }
    Ok(prompt)
}

/// Пользовательское сообщение для сцены.
pub fn user_message(template: &str, scene: &ScenePrompt) -> String {
    template.replace(SCENE_PLACEHOLDER, &render_scene(scene))
}

/// Текст блока сцены: таймкод, OCR и реплики.
pub fn render_scene(scene: &ScenePrompt) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Сцена {} · {}\n",
        scene.scene_id, scene.time_range
    ));
    out.push_str("\nРаспознанный на кадре текст (OCR):\n");
    let ocr = scene.ocr_text.trim();
    if ocr.is_empty() {
        out.push_str("(текст на кадре не распознан)\n");
    } else {
        out.push_str(ocr);
        out.push('\n');
    }
    out.push_str("\nРечь рядом с этой сценой:\n");
    let utterances = scene.utterances.trim();
    if utterances.is_empty() {
        out.push_str("(речи нет)\n");
    } else {
        out.push_str(utterances);
        out.push('\n');
    }
    out
}

/// Достать описание из ответа модели.
///
/// Ожидается JSON-объект с полем `description`. Пустое описание — ошибка:
/// описание либо есть, либо его нет вовсе.
pub fn parse_description(content: &str) -> Result<String, AgentError> {
    let json: Value = serde_json::from_str(content.trim()).map_err(|e| {
        AgentError::Response(format!("ответ модели не JSON (ожидался JSON-объект): {e}"))
    })?;
    let description = json
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            AgentError::Response("в ответе модели нет непустого поля description".into())
        })?;
    Ok(description.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prompt_includes_context_reference() {
        let context = ProjectContext {
            topic: "Демонстрация".into(),
            ..Default::default()
        };
        let prompt = system_prompt_with_context(None, &context).expect("промпт собран");
        assert!(prompt.contains("Тема записи: Демонстрация"));
        assert!(prompt.contains("{\"description\""));
    }

    #[test]
    fn empty_context_adds_nothing() {
        let prompt = system_prompt_with_context(None, &ProjectContext::default())
            .expect("промпт собран");
        assert_eq!(prompt, DEFAULT_SYSTEM_PROMPT);
    }

    #[test]
    fn user_message_fills_scene_block() {
        let scene = ScenePrompt {
            scene_id: 42,
            time_range: "00:23:14.200 — 00:23:41.000".into(),
            ocr_text: "Архитектура конвертера".into(),
            utterances: "[S1 00:23:16.000] и дальше мы передаём в CSV".into(),
        };
        let message = user_message(DEFAULT_USER_TEMPLATE, &scene);
        assert!(message.contains("Сцена 42"));
        assert!(message.contains("Архитектура конвертера"));
        assert!(message.contains("и дальше мы передаём в CSV"));
        assert!(!message.contains(SCENE_PLACEHOLDER));
    }

    #[test]
    fn missing_ocr_is_stated_explicitly() {
        let scene = ScenePrompt {
            scene_id: 1,
            time_range: "00:00:00.000 — 00:00:10.000".into(),
            ..Default::default()
        };
        let block = render_scene(&scene);
        assert!(block.contains("не распознан"));
        assert!(block.contains("речи нет"));
    }

    #[test]
    fn parses_description_from_json() {
        let description = parse_description(r#"{"description":"Слайд со схемой"}"#)
            .expect("описание разобрано");
        assert_eq!(description, "Слайд со схемой");
    }

    #[test]
    fn rejects_non_json_and_empty_description() {
        assert!(parse_description("просто текст").is_err());
        assert!(parse_description(r#"{"description":""}"#).is_err());
        assert!(parse_description(r#"{"other":"x"}"#).is_err());
    }
}
