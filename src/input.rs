use anyhow::{anyhow, Result};
use std::time::Duration;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F2, VK_F3, VK_F4,
    VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};

fn send_inputs(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        return Err(anyhow!(
            "SendInput sent {sent}/{} events (UIPI or blocked desktop?)",
            inputs.len()
        ));
    }
    Ok(())
}

fn unicode_key_event(code_unit: u16, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: code_unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn vk_key_event(vk: VIRTUAL_KEY, key_up: bool, extended: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Type arbitrary Unicode text (Russian Cyrillic, `Ё`, `«»`, `₽`, emojis via UTF-16LE surrogates)
/// completely independent of the active keyboard layout (`ЙЦУКЕН` / `QWERTY`).
pub fn type_unicode(text: &str) -> Result<()> {
    let mut batch: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
    // Checked between chunks, so that a stop cuts a long text short.
    let stop = crate::safety::KillSwitch::new();
    let send = |batch: &[INPUT]| {
        if stop.is_stopped() {
            return Err(anyhow!(stop.refusal()));
        }
        send_inputs(batch)
    };
    for ch in text.chars() {
        if ch == '\n' {
            batch.push(vk_key_event(VK_RETURN, false, false));
            batch.push(vk_key_event(VK_RETURN, true, false));
            continue;
        }
        if ch == '\t' {
            batch.push(vk_key_event(VK_TAB, false, false));
            batch.push(vk_key_event(VK_TAB, true, false));
            continue;
        }
        let mut units = [0u16; 2];
        for u in ch.encode_utf16(&mut units) {
            batch.push(unicode_key_event(*u, false));
            batch.push(unicode_key_event(*u, true));
        }
        // Flush in chunks to avoid hitting SendInput queue limits on long strings.
        if batch.len() >= 120 {
            send(&batch)?;
            batch.clear();
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    send(&batch)
}

/// Map key name to physical Windows Virtual Key code (layout-independent so Ctrl+C / Ctrl+V
/// work reliably when `ЙЦУКЕН` is active!).
pub fn parse_vk(key: &str) -> Result<(VIRTUAL_KEY, bool)> {
    let k = key.trim().to_lowercase();
    let res = match k.as_str() {
        "ctrl" | "control" => (VK_CONTROL, false),
        "alt" => (VK_MENU, false),
        "shift" => (VK_SHIFT, false),
        "win" | "meta" | "super" => (VK_LWIN, true),
        "enter" | "return" => (VK_RETURN, false),
        "esc" | "escape" => (VK_ESCAPE, false),
        "tab" => (VK_TAB, false),
        "backspace" | "bksp" => (VK_BACK, false),
        "del" | "delete" => (VK_DELETE, true),
        "home" => (VK_HOME, true),
        "end" => (VK_END, true),
        "pgup" | "pageup" => (VK_PRIOR, true),
        "pgdn" | "pagedown" => (VK_NEXT, true),
        "up" => (VK_UP, true),
        "down" => (VK_DOWN, true),
        "left" => (VK_LEFT, true),
        "right" => (VK_RIGHT, true),
        "space" => (VK_SPACE, false),
        "f1" => (VK_F1, false),
        "f2" => (VK_F2, false),
        "f3" => (VK_F3, false),
        "f4" => (VK_F4, false),
        "f5" => (VK_F5, false),
        "f6" => (VK_F6, false),
        "f7" => (VK_F7, false),
        "f8" => (VK_F8, false),
        "f9" => (VK_F9, false),
        "f10" => (VK_F10, false),
        "f11" => (VK_F11, false),
        "f12" => (VK_F12, false),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                (VIRTUAL_KEY(b.to_ascii_uppercase() as u16), false)
            } else {
                return Err(anyhow!("unsupported key char: '{key}'"));
            }
        }
        _ => return Err(anyhow!("unknown key: '{key}'")),
    };
    Ok(res)
}

pub fn hotkey(combo: &str) -> Result<()> {
    let parts: Vec<&str> = combo
        .split('+')
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(anyhow!("empty hotkey"));
    }
    let mut keys = Vec::with_capacity(parts.len());
    for p in parts {
        keys.push(parse_vk(p)?);
    }
    let mut inputs = Vec::with_capacity(keys.len() * 2);
    for &(vk, ext) in &keys {
        inputs.push(vk_key_event(vk, false, ext));
    }
    for &(vk, ext) in keys.iter().rev() {
        inputs.push(vk_key_event(vk, true, ext));
    }
    send_inputs(&inputs)
}

pub fn cursor_pos() -> Result<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe {
        GetCursorPos(&mut pt)?;
    }
    Ok((pt.x, pt.y))
}

pub fn move_cursor(x: i32, y: i32) -> Result<()> {
    unsafe {
        SetCursorPos(x, y)?;
    }
    Ok(())
}

pub fn click_xy(x: i32, y: i32, button: &str, clicks: u32, restore_cursor: bool) -> Result<()> {
    let saved = if restore_cursor {
        cursor_pos().ok()
    } else {
        None
    };
    let (down, up) = match button.trim().to_lowercase().as_str() {
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    };
    move_cursor(x, y)?;
    let mut inputs = Vec::with_capacity(clicks as usize * 2);
    for _ in 0..clicks.max(1) {
        inputs.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: down,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: up,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    send_inputs(&inputs)?;
    if let Some((ox, oy)) = saved {
        let _ = move_cursor(ox, oy);
    }
    Ok(())
}

pub fn scroll(delta_lines: i32) -> Result<()> {
    let wheel = delta_lines * 120;
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: wheel as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[input])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_vk_layout_independent() {
        assert_eq!(parse_vk("ctrl").unwrap().0, VK_CONTROL);
        assert_eq!(parse_vk("c").unwrap().0, VIRTUAL_KEY(b'C' as u16));
        assert_eq!(parse_vk("v").unwrap().0, VIRTUAL_KEY(b'V' as u16));
        assert_eq!(parse_vk("enter").unwrap().0, VK_RETURN);
    }
}
