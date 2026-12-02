//! Контекст проекта: термины, участники, тема.
//!
//! На вход модели кроме кадра разрешено подавать контекст записи (REQ-00014):
//! термины проекта (глоссарий), список участников и тему. Формат — YAML,
//! по образцу `transcript-optimizer` (`replacements.yaml` + `glossary.yaml`),
//! но в одном файле.
//!
//! Пример `project.yaml`:
//!
//! ```yaml
//! topic: "Миграция конвертера XLSX → CSV"
//! participants:
//!   - name: "Иван Петров"
//!     role: "разработчик"
//! terms:
//!   - canonical: "CSV"
//!     category: "форматы"
//!     variants: ["csv", "си-ве-си"]
//! ```
//!
//! На выход — компактный справочник «`варианты` → `канон` (категория)» и блок
//! участников; он подмешивается в системный промпт описания.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::AgentError;

/// Контекст проекта.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectContext {
    /// Тема записи.
    #[serde(default)]
    pub topic: String,
    /// Участники разговора.
    #[serde(default)]
    pub participants: Vec<Participant>,
    /// Термины проекта.
    #[serde(default)]
    pub terms: Vec<Term>,
}

/// Участник разговора.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub name: String,
    #[serde(default)]
    pub role: String,
}

/// Термин проекта: канон и его варианты написания.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Term {
    /// Каноническое написание.
    pub canonical: String,
    /// Категория («форматы», «системы» …) — необязательна.
    #[serde(default)]
    pub category: String,
    /// Варианты написания, которые надо понимать как тот же термин.
    #[serde(default)]
    pub variants: Vec<String>,
}

impl ProjectContext {
    /// Прочитать контекст из файла.
    pub fn load(path: &Path) -> Result<Self, AgentError> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            AgentError::Config(format!("не удалось прочитать контекст {}: {e}", path.display()))
        })?;
        serde_yaml::from_str(&content).map_err(|e| {
            AgentError::Config(format!("не разобран контекст {}: {e}", path.display()))
        })
    }

    /// Пуст ли контекст — тогда в промпт нечего добавлять.
    pub fn is_empty(&self) -> bool {
        self.topic.trim().is_empty() && self.participants.is_empty() && self.terms.is_empty()
    }

    /// Компактный справочник для системного промпта.
    ///
    /// Формат — по образцу `transcript-optimizer`: термины одной строкой
    /// «`варианты` → `канон` (категория)», участники — отдельным блоком.
    pub fn compact_reference(&self) -> String {
        let mut out = String::new();

        if !self.topic.trim().is_empty() {
            out.push_str(&format!("Тема записи: {}\n", self.topic.trim()));
        }

        if !self.participants.is_empty() {
            out.push_str("Участники:\n");
            for participant in &self.participants {
                let name = participant.name.trim();
                if name.is_empty() {
                    continue;
                }
                let role = participant.role.trim();
                if role.is_empty() {
                    out.push_str(&format!("- {name}\n"));
                } else {
                    out.push_str(&format!("- {name} ({role})\n"));
                }
            }
        }

        if !self.terms.is_empty() {
            out.push_str("Термины проекта:\n");
            for term in &self.terms {
                let canonical = term.canonical.trim();
                if canonical.is_empty() {
                    continue;
                }
                let mut line = String::new();
                let variants: Vec<&str> = term
                    .variants
                    .iter()
                    .map(|variant| variant.trim())
                    .filter(|variant| !variant.is_empty())
                    .collect();
                if !variants.is_empty() {
                    line.push_str(&variants.join(", "));
                    line.push_str(" → ");
                }
                line.push_str(canonical);
                let category = term.category.trim();
                if !category.is_empty() {
                    line.push_str(&format!(" ({category})"));
                }
                out.push_str(&format!("- {line}\n"));
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ProjectContext {
        ProjectContext {
            topic: "Миграция конвертера XLSX → CSV".into(),
            participants: vec![
                Participant {
                    name: "Иван Петров".into(),
                    role: "разработчик".into(),
                },
                Participant {
                    name: "Анна".into(),
                    role: String::new(),
                },
            ],
            terms: vec![
                Term {
                    canonical: "CSV".into(),
                    category: "форматы".into(),
                    variants: vec!["csv".into(), "си-ве-си".into()],
                },
                Term {
                    canonical: "Postgres Pro".into(),
                    category: String::new(),
                    variants: vec!["постгрес".into()],
                },
            ],
        }
    }

    #[test]
    fn compact_reference_lists_terms_and_participants() {
        let reference = sample().compact_reference();
        assert!(reference.contains("Тема записи: Миграция конвертера"));
        assert!(reference.contains("Иван Петров (разработчик)"));
        assert!(reference.contains("- Анна"));
        assert!(reference.contains("csv, си-ве-си → CSV (форматы)"));
        assert!(reference.contains("постгрес → Postgres Pro"));
    }

    #[test]
    fn empty_context_produces_nothing() {
        let context = ProjectContext::default();
        assert!(context.is_empty());
        assert!(context.compact_reference().is_empty());
    }

    #[test]
    fn parses_yaml_context() {
        let yaml = r#"
topic: "Демонстрация конвертера"
participants:
  - name: "Иван"
    role: "разработчик"
terms:
  - canonical: "CSV"
    category: "форматы"
    variants: ["csv"]
"#;
        let context: ProjectContext = serde_yaml::from_str(yaml).expect("YAML разобран");
        assert_eq!(context.participants.len(), 1);
        assert_eq!(context.terms.len(), 1);
        assert!(!context.is_empty());
    }
}
