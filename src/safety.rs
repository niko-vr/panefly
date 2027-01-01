use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsIconic,
    IsWindowVisible,
};

/// Global emergency stop flag triggered by double-Esc (or programmatic stop).
#[derive(Clone)]
pub struct KillSwitch {
    stopped: Arc<AtomicBool>,
    armed: Arc<AtomicBool>,
    last_trigger_ms: Arc<std::sync::atomic::AtomicU64>,
}

impl Default for KillSwitch {
    fn default() -> Self {
        Self::new()
    }
}

impl KillSwitch {
    pub fn new() -> Self {
        Self {
            stopped: Arc::new(AtomicBool::new(false)),
            armed: Arc::new(AtomicBool::new(true)),
            last_trigger_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub fn reset(&self) {
        self.stopped.store(false, Ordering::Release);
    }

    pub fn trigger(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    pub fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
    }

    /// Spawn a lightweight background thread polling Esc key transitions at 2ms cadence.
    /// Two Esc presses within `window` (default 450 ms) trigger immediate stop (<10 ms latency).
    pub fn start_double_esc_listener(&self, window: Duration) -> std::thread::JoinHandle<()> {
        let ks = self.clone();
        std::thread::Builder::new()
            .name("panefly-esc-watch".to_string())
            .spawn(move || {
                let mut was_down = false;
                let mut last_press: Option<Instant> = None;
                let start = Instant::now();
                while ks.armed.load(Ordering::Acquire) {
                    let down =
                        unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16) & 0x8000 != 0 };
                    let now = Instant::now();
                    if update_double_press(down, &mut was_down, &mut last_press, now, window) {
                        ks.trigger();
                        ks.last_trigger_ms.store(
                            now.duration_since(start).as_millis() as u64,
                            Ordering::Release,
                        );
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
            .expect("failed to spawn double-Esc listener thread")
    }
}

/// Pure transition logic for double-Esc detection so it can be unit-tested without injecting global Esc.
pub fn update_double_press(
    down: bool,
    was_down: &mut bool,
    last_press: &mut Option<Instant>,
    now: Instant,
    window: Duration,
) -> bool {
    let mut triggered = false;
    if down && !*was_down {
        if let Some(prev) = *last_press {
            if now.duration_since(prev) <= window {
                triggered = true;
                *last_press = None;
            } else {
                *last_press = Some(now);
            }
        } else {
            *last_press = Some(now);
        }
    }
    *was_down = down;
    triggered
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

    #[test]
    fn test_double_esc_transition() {
        let mut was_down = false;
        let mut last_press = None;
        let t0 = Instant::now();
        let win = Duration::from_millis(450);
        assert!(!update_double_press(
            true,
            &mut was_down,
            &mut last_press,
            t0,
            win
        ));
        assert!(!update_double_press(
            true,
            &mut was_down,
            &mut last_press,
            t0 + Duration::from_millis(50),
            win
        ));
        assert!(!update_double_press(
            false,
            &mut was_down,
            &mut last_press,
            t0 + Duration::from_millis(60),
            win
        ));
        assert!(update_double_press(
            true,
            &mut was_down,
            &mut last_press,
            t0 + Duration::from_millis(200),
            win
        ));
        assert!(!update_double_press(
            false,
            &mut was_down,
            &mut last_press,
            t0 + Duration::from_millis(210),
            win
        ));
        // Slow press outside window must NOT trigger
        assert!(!update_double_press(
            true,
            &mut was_down,
            &mut last_press,
            t0 + Duration::from_millis(300),
            win
        ));
        assert!(!update_double_press(
            false,
            &mut was_down,
            &mut last_press,
            t0 + Duration::from_millis(310),
            win
        ));
        assert!(!update_double_press(
            true,
            &mut was_down,
            &mut last_press,
            t0 + Duration::from_millis(900),
            win
        ));
    }
}
