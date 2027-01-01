use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(windows)]
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_BACK, VK_CANCEL, VK_CONTROL, VK_MENU, VK_PAUSE, VK_SHIFT,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GetClassNameW, GetMessageW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, IsIconic, IsWindowVisible, SetWindowsHookExW, KBDLLHOOKSTRUCT, MSG,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

/// Emergency stop, shared by every panefly process through a flag file, so it holds until the
/// user resumes, also across restarts.
#[derive(Clone)]
pub struct KillSwitch {
    flag: Arc<PathBuf>,
}

/// Holds the stop in this process when the flag file cannot be written.
static UNSAVED_STOP: AtomicBool = AtomicBool::new(false);

impl Default for KillSwitch {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
const LLKHF_INJECTED_ANY: u32 = 0x10 | 0x02;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chord {
    Stop,
    Resume,
}

/// Ctrl+Alt+Pause (or Ctrl+Alt+Backspace, for keyboards without Pause) stops; adding Shift
/// resumes, and only from a real key press, not one sent by a program.
#[cfg(windows)]
pub fn chord(vk: VIRTUAL_KEY, ctrl: bool, alt: bool, shift: bool, injected: bool) -> Option<Chord> {
    // Windows reports Pause as Cancel while Ctrl is held.
    if !(ctrl && alt) || ![VK_PAUSE, VK_CANCEL, VK_BACK].contains(&vk) {
        return None;
    }
    match (shift, injected) {
        (false, _) => Some(Chord::Stop),
        (true, false) => Some(Chord::Resume),
        (true, true) => None,
    }
}

#[cfg(windows)]
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let message = wparam.0 as u32;
    if code >= 0 && (message == WM_KEYDOWN || message == WM_SYSKEYDOWN) {
        let key = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let down = |vk: VIRTUAL_KEY| (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0;
        let injected = key.flags.0 & LLKHF_INJECTED_ANY != 0;
        match chord(
            VIRTUAL_KEY(key.vkCode as u16),
            down(VK_CONTROL),
            down(VK_MENU),
            down(VK_SHIFT),
            injected,
        ) {
            Some(Chord::Stop) => KillSwitch::new().trigger("hotkey"),
            Some(Chord::Resume) => KillSwitch::new().resume(),
            None => {}
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

impl KillSwitch {
    pub fn new() -> Self {
        Self::at(crate::config::app_data_dir().join("stopped"))
    }

    pub fn at(flag: PathBuf) -> Self {
        Self {
            flag: Arc::new(flag),
        }
    }

    pub fn is_stopped(&self) -> bool {
        // An unreadable flag counts as stopped.
        UNSAVED_STOP.load(Ordering::Acquire) || self.flag.try_exists().unwrap_or(true)
    }

    pub fn trigger(&self, source: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(dir) = self.flag.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(self.flag.as_ref(), format!("{source}\n{now}")).is_err() {
            UNSAVED_STOP.store(true, Ordering::Release);
        }
    }

    /// For the user's own controls only; no tool or command offers it.
    pub fn resume(&self) {
        let _ = std::fs::remove_file(self.flag.as_ref());
        UNSAVED_STOP.store(false, Ordering::Release);
    }

    /// What stopped it and how long ago.
    pub fn reason(&self) -> Option<String> {
        if !self.is_stopped() {
            return None;
        }
        let text = std::fs::read_to_string(self.flag.as_ref()).unwrap_or_default();
        let mut lines = text.lines();
        let source = lines.next().unwrap_or("unknown");
        let minutes = lines
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|at| {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
                Some(now.as_secs().saturating_sub(at) / 60)
            })
            .unwrap_or(0);
        Some(format!("{source}, {minutes} min ago"))
    }

    pub fn refusal(&self) -> String {
        format!(
            "stopped by kill-switch ({}); only the user can resume: Ctrl+Alt+Shift+Pause or the viewer button",
            self.reason().unwrap_or_default()
        )
    }

    /// Watches the keyboard for the stop and resume chords while this process lives.
    pub fn start_hotkey_listener(&self) {
        static LISTENER: Once = Once::new();
        LISTENER.call_once(|| {
            #[cfg(windows)]
            {
                let spawned = std::thread::Builder::new()
                    .name("panefly-stop-keys".to_string())
                    .spawn(|| unsafe {
                        if let Err(e) =
                            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0)
                        {
                            eprintln!("emergency stop keys are not available: {e}");
                            return;
                        }
                        // The hook is called from this message loop.
                        let mut msg = MSG::default();
                        while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
                    });
                if let Err(e) = spawned {
                    eprintln!("emergency stop keys are not available: {e}");
                }
            }
            #[cfg(not(windows))]
            {
                // Closest path: poll the flag file. Global chords need a platform hook
                // (X11/Wayland or macOS event tap) that is not wired here.
                let flag = crate::config::app_data_dir().join("stopped");
                let _ = std::thread::Builder::new()
                    .name("panefly-stop-keys".to_string())
                    .spawn(move || loop {
                        let _ = flag.try_exists();
                        std::thread::sleep(std::time::Duration::from_millis(400));
                    });
            }
        });
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct BlackoutRect {
    pub hwnd: isize,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub reason: String,
}

/// Patterns for sensitive windows (password managers, Russian banks, Gosuslugi, crypto wallets).
const SENSITIVE_KEYWORDS: &[&str] = &[
    "keepass",
    "bitwarden",
    "1password",
    "lastpass",
    "dashlane",
    "enpass",
    "proton pass",
    "nordpass",
    "keeper",
    "госуслуги",
    "gosuslugi",
    "сбербанк",
    "сбер онлайн",
    "sberbank",
    "т-банк",
    "тинькофф",
    "tbank",
    "tinkoff",
    "альфа-банк",
    "alfabank",
    "втб онлайн",
    "vtb.ru",
    "райффайзен",
    "беларусбанк",
    "belarusbank",
    "белагропромбанк",
    "приорбанк",
    "priorbank",
    "альфа-банк беларусь",
    "metamask",
    "ledger live",
    "trezor",
    "windows security",
    "безопасность windows",
    "credential ui",
    "диспетчер учетных данных",
    "passwords",
    "пароли",
];

const SENSITIVE_CLASSES: &[&str] = &[
    "credential dialog xaml host",
    "keepass",
    "tk_top_level_password",
];

pub fn is_sensitive_window(title: &str, class_name: &str) -> Option<&'static str> {
    let tl = title.to_lowercase();
    let cl = class_name.to_lowercase();
    for kw in SENSITIVE_KEYWORDS {
        if tl.contains(kw) {
            return Some(kw);
        }
    }
    for cls in SENSITIVE_CLASSES {
        if cl.contains(cls) {
            return Some(cls);
        }
    }
    None
}

/// Find visible windows inside (or overlapping) the target monitor bounds that must be blacked out
/// before any screenshot leaves the machine.
pub fn find_blackout_rects(
    monitor_left: i32,
    monitor_top: i32,
    monitor_right: i32,
    monitor_bottom: i32,
) -> Vec<BlackoutRect> {
    #[cfg(not(windows))]
    {
        let _ = (monitor_left, monitor_top, monitor_right, monitor_bottom);
        return crate::uia::sensitive_window_rects();
    }
    #[cfg(windows)]
    {
    struct Ctx {
        ml: i32,
        mt: i32,
        mr: i32,
        mb: i32,
        out: Vec<BlackoutRect>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let len = GetWindowTextLengthW(hwnd);
        let mut title = String::new();
        if len > 0 {
            let mut buf = vec![0u16; (len + 1) as usize];
            let read = GetWindowTextW(hwnd, &mut buf);
            if read > 0 {
                title = String::from_utf16_lossy(&buf[..read as usize]);
            }
        }
        let mut cbuf = [0u16; 128];
        let clen = GetClassNameW(hwnd, &mut cbuf);
        let class_name = if clen > 0 {
            String::from_utf16_lossy(&cbuf[..clen as usize])
        } else {
            String::new()
        };

        if let Some(reason) = is_sensitive_window(&title, &class_name) {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let l = rect.left.max(ctx.ml);
                let t = rect.top.max(ctx.mt);
                let r = rect.right.min(ctx.mr);
                let b = rect.bottom.min(ctx.mb);
                if r > l && b > t {
                    ctx.out.push(BlackoutRect {
                        hwnd: hwnd.0 as isize,
                        left: l - ctx.ml,
                        top: t - ctx.mt,
                        right: r - ctx.ml,
                        bottom: b - ctx.mt,
                        reason: reason.to_string(),
                    });
                }
            }
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        ml: monitor_left,
        mt: monitor_top,
        mr: monitor_right,
        mb: monitor_bottom,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
    }
}

/// Mask known secret shapes so logs/diagnostics never leak keys or tokens.
/// Adapted in spirit from petrunner's rules & wingmode's zero-secret-logging discipline.
pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for prefix in [
        "sk-", "sk_live_", "sk_test_", "ghp_", "gho_", "AIza", "tvly-", "tb-",
    ] {
        while let Some(pos) = out.find(prefix) {
            let rest = &out[pos + prefix.len()..];
            let token_len = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.')
                .count();
            if token_len >= 12 {
                let end = pos + prefix.len() + token_len;
                out.replace_range(pos..end, "[REDACTED]");
            } else {
                break;
            }
        }
    }
    // Redact Bearer tokens
    let lower = out.to_lowercase();
    if let Some(idx) = lower.find("bearer ") {
        let after = idx + 7;
        let tok_len = out[after..]
            .bytes()
            .take_while(|b| !b.is_ascii_whitespace() && *b != b'"' && *b != b'\'')
            .count();
        if tok_len >= 8 {
            out.replace_range(after..after + tok_len, "[REDACTED]");
        }
    }
    out
}

/// Actions requiring explicit human confirmation before execution in autonomous mode.
pub fn requires_human_confirm(cmd_summary: &str) -> Option<&'static str> {
    let s = cmd_summary.to_lowercase();
    for (kw, reason) in [
        ("delete", "deletion"),
        ("удал", "удаление"),
        ("format", "disk format"),
        ("оплат", "оплата"),
        ("pay", "payment"),
        ("checkout", "purchase"),
        ("transfer", "transfer"),
        ("перевод", "перевод"),
        ("rm -rf", "destructive shell"),
        ("password", "credentials"),
        ("пароль", "учётные данные"),
    ] {
        if s.contains(kw) {
            return Some(reason);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sensitive_window_detection() {
        assert!(is_sensitive_window("KeePassXC - Vault", "Qt5QWindowIcon").is_some());
        assert!(is_sensitive_window("СберБанк Онлайн - Chrome", "Chrome_WidgetWin_1").is_some());
        assert!(is_sensitive_window("Госуслуги — вход", "MozillaWindowClass").is_some());
        assert!(is_sensitive_window("Untitled - Notepad", "Notepad").is_none());
    }

    #[test]
    fn test_redact_secrets() {
        let prefix = "sk-";
        let body = "1234567890abcdef123456";
        let s = format!("err Authorization: Bearer {prefix}{body}");
        let r = redact_secrets(&s);
        assert!(!r.contains(body));
        assert!(r.contains("[REDACTED]"));
    }

    #[cfg(windows)]
    #[test]
    fn stop_and_resume_chords() {
        for key in [VK_PAUSE, VK_CANCEL, VK_BACK] {
            assert_eq!(chord(key, true, true, false, false), Some(Chord::Stop));
            assert_eq!(chord(key, true, true, false, true), Some(Chord::Stop));
            assert_eq!(chord(key, true, true, true, false), Some(Chord::Resume));
            assert_eq!(chord(key, true, true, true, true), None);
        }
        assert_eq!(chord(VK_BACK, true, false, false, false), None);
        assert_eq!(chord(VK_SHIFT, true, true, false, false), None);
    }

    #[test]
    fn stop_is_shared_and_lasts_until_resume() {
        let dir = std::env::temp_dir().join(format!("panefly-stop-{}", std::process::id()));
        let first = KillSwitch::at(dir.join("stopped"));
        let second = KillSwitch::at(dir.join("stopped"));
        assert!(!second.is_stopped());
        first.trigger("test");
        assert!(second.is_stopped());
        assert!(second.refusal().contains("test, 0 min ago"));
        second.resume();
        assert!(!first.is_stopped());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
