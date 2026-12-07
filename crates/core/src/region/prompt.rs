//! Промпты распознавания текста в выделенной области — REQ-00015.
//!
//! Отдельный промпт от описаний сцен: задача другая. Модель получает
//! кроп выделения и должна вернуть текст **дословно** — без пересказа и без
//! правок. Ответ строго JSON: `{"text": "…"}`; разбор строгий, как и в слое
//! описаний (REQ-00014).

use asisay_video_format::Roi;

use crate::agent::AgentError;

/// Встроенный системный промпт.
pub const DEFAULT_SYSTEM_PROMPT: &str = "\
Ты — ассистент, который распознаёт текст на изображении.

На изображении передан выделенный фрагмент кадра видеозаписи. Твоя задача —
распознать текст, который написан именно в этом фрагменте.

Правила:
- отвечай на русском языке;
- переписывай текст дословно: не пересказывай, не исправляй и не добавляй
  от себя;
- сохраняй порядок строк и разбивку на строки;
- если в выделенной области нет текста, верни пустую строку;
- ответ строго в JSON, без текста вокруг: {\"text\": \"<текст>\"}";

/// Встроенный шаблон пользовательского сообщения.
pub const DEFAULT_USER_TEMPLATE: &str = "\
Плейсолдер {roi}

Распознай текст в выделенной области кадра.";

/// Плейсолдер выделения в пользовательском шаблоне.
pub const ROI_PLACEHOLDER: &str = "{roi}";

/// Системный промпт распознавания фрагмента.
pub fn region_system_prompt() -> String {
    DEFAULT_SYSTEM_PROMPT.to_string()
}

/// Пользовательское сообщение: выделение описано словами, чтобы модель
/// понимала, что перед ней именно фрагмент.
pub fn region_user_message(roi: &Roi) -> String {
    DEFAULT_USER_TEMPLATE.replace(ROI_PLACEHOLDER, &describe_roi(roi))
}

/// Описание выделения словами — модель не знает координат кадра.
fn describe_roi(roi: &Roi) -> String {
    format!(
        "Выделенный фрагмент: левый верхний угол ({:.0}, {:.0}), \
         размер {:.0}×{:.0} пикселей.",
        roi.x, roi.y, roi.width, roi.height
    )
}

/// Достать текст из ответа модели.
///
/// Ожидается JSON-объект с полем `text`. Пустой текст — ошибка: результат
/// либо есть, либо его нет вовсе.
pub fn parse_region_text(content: &str) -> Result<String, AgentError> {
    let json: serde_json::Value = serde_json::from_str(content.trim()).map_err(|e| {
        AgentError::Response(format!("ответ модели не JSON (ожидался JSON-объект): {e}"))
    })?;
    let text = json
        .get("text")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .ok_or_else(|| AgentError::Response("в ответе модели нет поля text".into()))?;
    if text.is_empty() {
        return Err(AgentError::Response(
            "в ответе модели пустой текст: в выделенной области ничего не найдено".into(),
        ));
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roi() -> Roi {
        Roi {
            x: 100.0,
            y: 200.0,
            width: 400.0,
            height: 120.0,
        }
    }

    #[test]
    fn system_prompt_asks_for_json() {
        assert!(region_system_prompt().contains("{\"text\""));
    }

    #[test]
    fn user_message_describes_the_selection() {
        let message = region_user_message(&roi());
        assert!(!message.contains(ROI_PLACEHOLDER), "плейсолдер заменён");
        assert!(message.contains("400"), "размер выделения назван: {message}");
        assert!(message.contains("Распознай текст"), "{message}");
    }

    #[test]
    fn parses_text_from_json() {
        let text = parse_region_text(r#"{"text":"Создать отчёт"}"#).expect("текст разобран");
        assert_eq!(text, "Создать отчёт");
    }

    #[test]
    fn rejects_non_json_and_empty_text() {
        assert!(parse_region_text("просто текст").is_err());
        assert!(parse_region_text(r#"{"text":""}"#).is_err());
        assert!(parse_region_text(r#"{"other":"x"}"#).is_err());
    }
}
