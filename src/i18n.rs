//! Minimal EN/RU localization helper shared by the viewer and floating bar.
//! Picks language from `--lang`, `PANEFLY_LANG`, or the OS UI language.

#[cfg(windows)]
use windows::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Ru,
}

impl Lang {
    pub fn detect(override_arg: Option<&str>) -> Self {
        if let Some(raw) = override_arg {
            if let Some(l) = Self::parse(raw) {
                return l;
            }
        }
        if let Ok(env_val) = std::env::var("PANEFLY_LANG") {
            if let Some(l) = Self::parse(&env_val) {
                return l;
            }
        }
        if ui_language_is_russian() {
            Self::Ru
        } else {
            Self::En
        }
    }

}

fn ui_language_is_russian() -> bool {
    #[cfg(windows)]
    {
        let lid = unsafe { GetUserDefaultUILanguage() };
        return (lid & 0x03FF) == 0x19;
    }
    #[cfg(not(windows))]
    {
        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(v) = std::env::var(key) {
                let l = v.to_ascii_lowercase();
                if l.starts_with("ru") {
                    return true;
                }
                if !l.is_empty() && l != "c" && l != "posix" {
                    return false;
                }
            }
        }
        false
    }
}

impl Lang {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ru" | "rus" | "russian" => Some(Self::Ru),
            "en" | "eng" | "english" => Some(Self::En),
            _ => None,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::En => Self::Ru,
            Self::Ru => Self::En,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "EN",
            Self::Ru => "RU",
        }
    }

    pub fn viewer_title(self, source: &str) -> String {
        match self {
            Self::En => format!("Panefly — agent screen [{source}]"),
            Self::Ru => format!("Panefly — экран агента [{source}]"),
        }
    }

    pub fn pause(self, paused: bool) -> &'static str {
        match (self, paused) {
            (Self::En, false) => "Pause",
            (Self::En, true) => "Resume",
            (Self::Ru, false) => "Пауза",
            (Self::Ru, true) => "Пуск",
        }
    }

    pub fn run_label(self) -> &'static str {
        match self {
            Self::En => "Open:",
            Self::Ru => "Открыть:",
        }
    }

    pub fn run_button(self) -> &'static str {
        match self {
            Self::En => "Run",
            Self::Ru => "Запустить",
        }
    }

    pub fn pick_file(self) -> &'static str {
        match self {
            Self::En => "File…",
            Self::Ru => "Файл…",
        }
    }

    pub fn browser(self) -> &'static str {
        match self {
            Self::En => "Browser",
            Self::Ru => "Браузер",
        }
    }

    pub fn opening(self, what: &str) -> String {
        match self {
            Self::En => format!("Opening {what}…"),
            Self::Ru => format!("Открываю {what}…"),
        }
    }

    pub fn open_failed(self, why: &str) -> String {
        match self {
            Self::En => format!("Not opened: {why}"),
            Self::Ru => format!("Не открылось: {why}"),
        }
    }

    pub fn no_window(self) -> &'static str {
        match self {
            Self::En => "No window yet: the program may be slow, windowless, or open elsewhere",
            Self::Ru => "Окна пока нет: программа долго грузится, без окна или открылась не здесь",
        }
    }

    pub fn tray_tip(self, stopped: bool) -> &'static str {
        match (self, stopped) {
            (Self::En, false) => "Panefly: agent screen",
            (Self::En, true) => "Panefly: agents are stopped",
            (Self::Ru, false) => "Panefly: экран агента",
            (Self::Ru, true) => "Panefly: агенты остановлены",
        }
    }

    pub fn tray_started(self) -> &'static str {
        match self {
            Self::En => "An agent started working on the hidden screen. Click to watch.",
            Self::Ru => "Агент начал работать на скрытом экране. Щёлкните, чтобы посмотреть.",
        }
    }

    pub fn tray_open(self) -> &'static str {
        match self {
            Self::En => "Show the screen",
            Self::Ru => "Показать экран",
        }
    }

    pub fn tray_close_all(self) -> &'static str {
        match self {
            Self::En => "Close everything there",
            Self::Ru => "Закрыть всё на скрытом экране",
        }
    }

    pub fn stop_agents(self, stopped: bool) -> &'static str {
        match (self, stopped) {
            (Self::En, false) => "Stop agents",
            (Self::En, true) => "Allow agents",
            (Self::Ru, false) => "Стоп агентам",
            (Self::Ru, true) => "Разрешить",
        }
    }

    pub fn agents_stopped(self, reason: &str) -> String {
        match self {
            Self::En => format!(
                "Agents are stopped ({reason}) · Allow agents button or Ctrl+Alt+Shift+Pause"
            ),
            Self::Ru => format!(
                "Агенты остановлены ({reason}) · кнопка «Разрешить» или Ctrl+Alt+Shift+Pause"
            ),
        }
    }

    pub fn refresh(self) -> &'static str {
        match self {
            Self::En => "Refresh",
            Self::Ru => "Обновить",
        }
    }

    pub fn snapshot(self) -> &'static str {
        match self {
            Self::En => "Snapshot",
            Self::Ru => "Снимок",
        }
    }

    pub fn state_tag(self, paused: bool) -> &'static str {
        match (self, paused) {
            (_, false) => "LIVE",
            (Self::En, true) => "PAUSED",
            (Self::Ru, true) => "ПАУЗА",
        }
    }

    pub fn win_short(self) -> &'static str {
        match self {
            Self::En => "win",
            Self::Ru => "окн.",
        }
    }

    pub fn ms_short(self) -> &'static str {
        match self {
            Self::En => "ms",
            Self::Ru => "мс",
        }
    }

    pub fn waiting_frame(self, source: &str) -> String {
        match self {
            Self::En => format!("Panefly [{source}] · waiting for frame..."),
            Self::Ru => format!("Panefly [{source}] · ожидание кадра..."),
        }
    }

    pub fn error_prefix(self, source: &str, err: &str) -> String {
        match self {
            Self::En => format!("Panefly [{source}] · error: {err}"),
            Self::Ru => format!("Panefly [{source}] · ошибка: {err}"),
        }
    }

    pub fn no_frame(self) -> &'static str {
        match self {
            Self::En => "No frame to save",
            Self::Ru => "Нет кадра для сохранения",
        }
    }

    pub fn saved_prefix(self, path: &str) -> String {
        match self {
            Self::En => format!("Saved: {path}"),
            Self::Ru => format!("Сохранено: {path}"),
        }
    }

    pub fn snapshot_err(self, err: &str) -> String {
        match self {
            Self::En => format!("Snapshot error: {err}"),
            Self::Ru => format!("Ошибка снимка: {err}"),
        }
    }

    pub fn mode_sandbox(self) -> &'static str {
        match self {
            Self::En => "Sandbox",
            Self::Ru => "Песочница",
        }
    }

    pub fn mode_screen(self) -> &'static str {
        match self {
            Self::En => "Screen",
            Self::Ru => "Экран",
        }
    }

    pub fn run(self, busy: bool) -> &'static str {
        match (self, busy) {
            (Self::En, false) => "Run",
            (Self::En, true) => "Stop",
            (Self::Ru, false) => "Пуск",
            (Self::Ru, true) => "Стоп",
        }
    }

    pub fn view(self) -> &'static str {
        match self {
            Self::En => "View",
            Self::Ru => "Окно",
        }
    }

    pub fn speak(self) -> &'static str {
        match self {
            Self::En => "Say",
            Self::Ru => "Голос",
        }
    }

    pub fn bar_idle_hint(self) -> &'static str {
        match self {
            Self::En => "Ready · Enter to run · Ctrl+Alt+Pause stops",
            Self::Ru => "Готов · Enter — запуск · Ctrl+Alt+Pause — стоп",
        }
    }

    pub fn bar_placeholder(self) -> &'static str {
        match self {
            Self::En => "Ask Panefly or type a local command...",
            Self::Ru => "Команда для Panefly...",
        }
    }

    pub fn bar_running(self) -> &'static str {
        match self {
            Self::En => "Running...",
            Self::Ru => "Выполняю...",
        }
    }

    pub fn bar_stopped(self) -> &'static str {
        match self {
            Self::En => "Stopped · Ctrl+Alt+Shift+Pause resumes",
            Self::Ru => "Стоп · снять: Ctrl+Alt+Shift+Pause",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lang_parse_and_toggle() {
        assert_eq!(Lang::parse("ru"), Some(Lang::Ru));
        assert_eq!(Lang::parse("EN"), Some(Lang::En));
        assert_eq!(Lang::parse("de"), None);
        assert_eq!(Lang::En.toggle(), Lang::Ru);
        assert_eq!(Lang::Ru.toggle(), Lang::En);
        assert_eq!(Lang::En.pause(false), "Pause");
        assert_eq!(Lang::Ru.pause(false), "Пауза");
    }
}
