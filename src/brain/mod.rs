pub mod http_stream;
pub mod realtime_ws;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ActionCmd {
    Click {
        x: i32,
        y: i32,
        button: String,
        clicks: u32,
    },
    Press {
        id: usize,
    },
    Type {
        text: String,
    },
    Hotkey {
        combo: String,
    },
    Scroll {
        delta_lines: i32,
    },
    Circle {
        target: String,
        label: String,
    },
    Say {
        text: String,
    },
    Wait {
        ms: u64,
    },
    Done {
        summary: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct StepMetrics {
    pub model: String,
    pub used_fallback: bool,
    pub ttft_ms: f64,
    pub first_action_ms: Option<f64>,
    pub total_ms: f64,
    pub commands_count: usize,
    pub raw_output: String,
}

/// Parse one line from the Freefall-inspired compact command DSL:
///   press #12
///   click 320 180
///   rclick 320 180
///   dclick 320 180
///   type "Привет, мир!"
///   hotkey ctrl+c
///   scroll down 5
///   scroll up 5
///   circle #12 "Click here"
///   say "Opening settings"
///   wait 300
///   done "Finished"
pub fn parse_action_line(raw_line: &str) -> Option<ActionCmd> {
    let line = raw_line
        .trim()
        .trim_start_matches('-')
        .trim_start_matches('*')
        .trim_start_matches('`')
        .trim_end_matches('`')
        .trim();
    if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
        return None;
    }

    let (verb_raw, rest) = match line.split_once(char::is_whitespace) {
        Some((v, r)) => (v, r.trim()),
        None => (line, ""),
    };
    let verb = verb_raw.to_lowercase();

    match verb.as_str() {
        "press" => {
            let num = rest.trim_start_matches('#').split_whitespace().next()?;
            let id = num.parse::<usize>().ok()?;
            Some(ActionCmd::Press { id })
        }
        "click" | "rclick" | "dclick" => {
            let mut it = rest.split_whitespace();
            let xs = it.next()?.trim_end_matches(',');
            let ys = it.next()?.trim_end_matches(',');
            let x = xs.parse::<i32>().ok()?;
            let y = ys.parse::<i32>().ok()?;
            let (button, clicks) = match verb.as_str() {
                "rclick" => ("right".to_string(), 1),
                "dclick" => ("left".to_string(), 2),
                _ => ("left".to_string(), 1),
            };
            Some(ActionCmd::Click {
                x,
                y,
                button,
                clicks,
            })
        }
        "type" => {
            let text = unquote(rest);
            if text.is_empty() {
                None
            } else {
                Some(ActionCmd::Type { text })
            }
        }
        "hotkey" | "key" => {
            let combo = rest.trim_matches('"').trim_matches('\'').to_string();
            if combo.is_empty() {
                None
            } else {
                Some(ActionCmd::Hotkey { combo })
            }
        }
        "scroll" => {
            let mut it = rest.split_whitespace();
            let dir = it.next().unwrap_or("down").to_lowercase();
            let amt = it
                .next()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(5)
                .clamp(1, 20);
            let delta_lines = if dir == "up" || dir == "вверх" {
                amt
            } else {
                -amt
            };
            Some(ActionCmd::Scroll { delta_lines })
        }
        "circle" | "guide" => {
            let (target, label) = match rest.split_once(char::is_whitespace) {
                Some((t, l)) => (t.to_string(), unquote(l)),
                None => (rest.to_string(), String::new()),
            };
            if target.is_empty() {
                None
            } else {
                Some(ActionCmd::Circle { target, label })
            }
        }
        "say" => Some(ActionCmd::Say {
            text: unquote(rest),
        }),
        "wait" | "sleep" => {
            let ms = rest.parse::<u64>().unwrap_or(200).min(10_000);
            Some(ActionCmd::Wait { ms })
        }
        "done" => Some(ActionCmd::Done {
            summary: unquote(rest),
        }),
        _ => None,
    }
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\n", "\n")
            .replace("\\\\", "\\")
    } else {
        t.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_dsl() {
        assert_eq!(
            parse_action_line("press #7"),
            Some(ActionCmd::Press { id: 7 })
        );
        assert_eq!(
            parse_action_line("click 320, 180"),
            Some(ActionCmd::Click {
                x: 320,
                y: 180,
                button: "left".to_string(),
                clicks: 1
            })
        );
        assert_eq!(
            parse_action_line("type \"Привет, Ё₽!\""),
            Some(ActionCmd::Type {
                text: "Привет, Ё₽!".to_string()
            })
        );
        assert_eq!(
            parse_action_line("hotkey ctrl+c"),
            Some(ActionCmd::Hotkey {
                combo: "ctrl+c".to_string()
            })
        );
        assert_eq!(
            parse_action_line("done \"Готово\""),
            Some(ActionCmd::Done {
                summary: "Готово".to_string()
            })
        );
    }
}
