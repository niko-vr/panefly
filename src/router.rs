use serde::Serialize;

/// Layer 0 instant local command — executes in <50 ms with zero LLM/API calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum LocalAction {
    Scroll { delta_lines: i32 },
    Hotkey { combo: String },
    TypeText { text: String },
    PressByName { name: String },
    PressById { id: usize },
    Stop,
    ClearOverlay,
}

pub fn parse_local_command(input: &str) -> Option<LocalAction> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();

    match lower.as_str() {
        "стоп" | "stop" | "отмена" | "cancel" => return Some(LocalAction::Stop),
        "очисти" | "clear" | "убери подсказки" => {
            return Some(LocalAction::ClearOverlay)
        }
        "скролл вниз" | "прокрути вниз" | "ниже" | "scroll down" => {
            return Some(LocalAction::Scroll { delta_lines: -5 })
        }
        "скролл вверх" | "прокрути вверх" | "выше" | "scroll up" => {
            return Some(LocalAction::Scroll { delta_lines: 5 })
        }
        "новая вкладка" | "new tab" => {
            return Some(LocalAction::Hotkey {
                combo: "ctrl+t".to_string(),
            })
        }
        "закрой вкладку" | "close tab" => {
            return Some(LocalAction::Hotkey {
                combo: "ctrl+w".to_string(),
            })
        }
        "следующая вкладка" | "next tab" => {
            return Some(LocalAction::Hotkey {
                combo: "ctrl+tab".to_string(),
            })
        }
        "назад" | "back" => {
            return Some(LocalAction::Hotkey {
                combo: "alt+left".to_string(),
            })
        }
        "вперед" | "вперёд" | "forward" => {
            return Some(LocalAction::Hotkey {
                combo: "alt+right".to_string(),
            })
        }
        "копируй" | "скопируй" | "copy" => {
            return Some(LocalAction::Hotkey {
                combo: "ctrl+c".to_string(),
            })
        }
        "вставь" | "paste" => {
            return Some(LocalAction::Hotkey {
                combo: "ctrl+v".to_string(),
            })
        }
        "выдели все" | "выдели всё" | "select all" => {
            return Some(LocalAction::Hotkey {
                combo: "ctrl+a".to_string(),
            })
        }
        "отмени" | "undo" => {
            return Some(LocalAction::Hotkey {
                combo: "ctrl+z".to_string(),
            })
        }
        _ => {}
    }

    for prefix in ["нажми ", "кликни ", "press ", "click "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let arg = rest.trim();
            if let Some(num) = arg.strip_prefix('#') {
                if let Ok(id) = num.parse::<usize>() {
                    return Some(LocalAction::PressById { id });
                }
            }
            if !arg.is_empty() {
                let orig = &trimmed[trimmed.len() - rest.len()..];
                return Some(LocalAction::PressByName {
                    name: orig.trim().trim_matches('"').to_string(),
                });
            }
        }
    }

    for prefix in ["напечатай ", "введи ", "печатай ", "type "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            if !rest.is_empty() {
                let orig = &trimmed[trimmed.len() - rest.len()..];
                return Some(LocalAction::TypeText {
                    text: orig.trim_matches('"').to_string(),
                });
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_local_commands() {
        assert_eq!(
            parse_local_command("скролл вниз"),
            Some(LocalAction::Scroll { delta_lines: -5 })
        );
        assert_eq!(
            parse_local_command("нажми #12"),
            Some(LocalAction::PressById { id: 12 })
        );
        assert_eq!(
            parse_local_command("нажми Сохранить"),
            Some(LocalAction::PressByName {
                name: "Сохранить".to_string()
            })
        );
        assert_eq!(
            parse_local_command("напечатай Привет, Ё₽!"),
            Some(LocalAction::TypeText {
                text: "Привет, Ё₽!".to_string()
            })
        );
        assert_eq!(parse_local_command("разберись с этим письмом"), None);
    }
}
