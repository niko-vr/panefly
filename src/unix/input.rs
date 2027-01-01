use anyhow::{anyhow, Result};

pub fn type_unicode(text: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        return linux_type(text);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_type(text);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = text;
        Err(anyhow!("typing is not implemented on this platform"))
    }
}

pub fn parse_vk(key: &str) -> Result<(u16, bool)> {
    let k = key.trim().to_lowercase();
    let res = match k.as_str() {
        "ctrl" | "control" => (0x11, false),
        "alt" => (0x12, false),
        "shift" => (0x10, false),
        "win" | "meta" | "super" => (0x5B, true),
        "enter" | "return" => (0x0D, false),
        "esc" | "escape" => (0x1B, false),
        "tab" => (0x09, false),
        "backspace" | "bksp" => (0x08, false),
        "del" | "delete" => (0x2E, true),
        "home" => (0x24, true),
        "end" => (0x23, true),
        "pgup" | "pageup" => (0x21, true),
        "pgdn" | "pagedown" => (0x22, true),
        "up" => (0x26, true),
        "down" => (0x28, true),
        "left" => (0x25, true),
        "right" => (0x27, true),
        "space" => (0x20, false),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                (b.to_ascii_uppercase() as u16, false)
            } else {
                return Err(anyhow!("unsupported key char: '{key}'"));
            }
        }
        s if s.starts_with('f') && s[1..].parse::<u8>().ok().is_some_and(|n| (1..=12).contains(&n)) => {
            (0x70 + s[1..].parse::<u16>().unwrap() - 1, false)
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
    #[cfg(target_os = "linux")]
    {
        return linux_hotkey(&parts);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_hotkey(&parts);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(anyhow!("hotkey is not implemented on this platform"))
    }
}

pub fn cursor_pos() -> Result<(i32, i32)> {
    #[cfg(target_os = "linux")]
    {
        let x = crate::x11::X11::default()?;
        return crate::x11::cursor_pos(&x);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_cursor();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Err(anyhow!("cursor_pos unavailable"))
}

pub fn move_cursor(x: i32, y: i32) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let d = crate::x11::X11::default()?;
        return crate::x11::warp(&d, x, y);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_warp(x, y);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (x, y);
        Err(anyhow!("move_cursor unavailable"))
    }
}

pub fn click_xy(x: i32, y: i32, button: &str, clicks: u32, restore_cursor: bool) -> Result<()> {
    let saved = if restore_cursor { cursor_pos().ok() } else { None };
    move_cursor(x, y)?;
    #[cfg(target_os = "linux")]
    {
        let d = crate::x11::X11::default()?;
        let btn = match button.trim().to_lowercase().as_str() {
            "right" => 3,
            "middle" => 2,
            _ => 1,
        };
        for _ in 0..clicks.max(1) {
            crate::x11::fake_button(&d, btn, true)?;
            crate::x11::fake_button(&d, btn, false)?;
        }
    }
    #[cfg(target_os = "macos")]
    {
        macos_click(x, y, button, clicks)?;
    }
    if let Some((ox, oy)) = saved {
        let _ = move_cursor(ox, oy);
    }
    Ok(())
}

pub fn scroll(delta_lines: i32) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let d = crate::x11::X11::default()?;
        let btn = if delta_lines >= 0 { 4 } else { 5 };
        for _ in 0..delta_lines.abs().max(1) {
            crate::x11::fake_button(&d, btn, true)?;
            crate::x11::fake_button(&d, btn, false)?;
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        return macos_scroll(delta_lines);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = delta_lines;
        Err(anyhow!("scroll unavailable"))
    }
}

#[cfg(target_os = "linux")]
fn linux_type(text: &str) -> Result<()> {
    let x = crate::x11::X11::default()?;
    for ch in text.chars() {
        let keysym = char_to_keysym(ch);
        if let Some(code) = crate::x11::keycode_for_keysym(&x, keysym) {
            crate::x11::fake_key(&x, code, true)?;
            crate::x11::fake_key(&x, code, false)?;
        } else {
            // Fallback: xdotool if the layout cannot produce this keysym.
            let status = std::process::Command::new("xdotool")
                .args(["type", "--clearmodifiers", "--", &ch.to_string()])
                .status();
            if !matches!(status, Ok(s) if s.success()) {
                return Err(anyhow!(
                    "cannot type U+{:04X} on this X11 layout (Unicode injection needs a remapped key or xdotool)",
                    ch as u32
                ));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_hotkey(parts: &[&str]) -> Result<()> {
    let x = crate::x11::X11::default()?;
    let mut codes = Vec::new();
    for p in parts {
        let (vk, _) = parse_vk(p)?;
        let keysym = vk_to_keysym(vk);
        let code = crate::x11::keycode_for_keysym(&x, keysym)
            .ok_or_else(|| anyhow!("no X11 keycode for {p}"))?;
        codes.push(code);
    }
    for c in &codes {
        crate::x11::fake_key(&x, *c, true)?;
    }
    for c in codes.iter().rev() {
        crate::x11::fake_key(&x, *c, false)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn char_to_keysym(ch: char) -> u32 {
    let c = ch as u32;
    if c < 0x100 {
        c
    } else {
        0x0100_0000 + c
    }
}

#[cfg(target_os = "linux")]
fn vk_to_keysym(vk: u16) -> u32 {
    match vk {
        0x11 => 0xFFE3,       // Control_L
        0x12 => 0xFFE9,       // Alt_L
        0x10 => 0xFFE1,       // Shift_L
        0x5B => 0xFFEB,       // Super_L
        0x0D => 0xFF0D,       // Return
        0x1B => 0xFF1B,       // Escape
        0x09 => 0xFF09,       // Tab
        0x08 => 0xFF08,       // BackSpace
        0x2E => 0xFFFF,       // Delete
        0x24 => 0xFF50,       // Home
        0x23 => 0xFF57,       // End
        0x21 => 0xFF55,       // Prior
        0x22 => 0xFF56,       // Next
        0x26 => 0xFF52,       // Up
        0x28 => 0xFF54,       // Down
        0x25 => 0xFF51,       // Left
        0x27 => 0xFF53,       // Right
        0x20 => 0x0020,       // space
        v if (0x70..=0x7B).contains(&v) => 0xFFBE + (v - 0x70) as u32,
        v if (b'A' as u16..=b'Z' as u16).contains(&v) => (v as u8).to_ascii_lowercase() as u32,
        v if (b'0' as u16..=b'9' as u16).contains(&v) => v as u32,
        other => other as u32,
    }
}

#[cfg(target_os = "macos")]
fn macos_type(text: &str) -> Result<()> {
    use core_graphics::event::{CGEvent, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| anyhow!("CGEventSource failed"))?;
    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let units = ch.encode_utf16(&mut buf);
        let down = CGEvent::new_keyboard_event(src.clone(), 0, true)
            .map_err(|_| anyhow!("keyboard event failed"))?;
        down.set_string_from_utf16_unchecked(units);
        down.post(CGEventTapLocation::HID);
        let up = CGEvent::new_keyboard_event(src.clone(), 0, false)
            .map_err(|_| anyhow!("keyboard event failed"))?;
        up.set_string_from_utf16_unchecked(units);
        up.post(CGEventTapLocation::HID);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_hotkey(parts: &[&str]) -> Result<()> {
    // Closest path: System Events keystroke. Needs Accessibility permission.
    let mut mods = Vec::new();
    let mut key = None;
    for p in parts {
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.push("control down"),
            "alt" => mods.push("option down"),
            "shift" => mods.push("shift down"),
            "win" | "meta" | "super" | "cmd" | "command" => mods.push("command down"),
            other => key = Some(other.to_string()),
        }
    }
    let key = key.ok_or_else(|| anyhow!("hotkey needs a non-modifier key"))?;
    let using = if mods.is_empty() {
        String::new()
    } else {
        format!(" using {{{}}}", mods.join(", "))
    };
    let script = format!(
        "tell application \"System Events\" to keystroke \"{key}\"{using}"
    );
    let status = std::process::Command::new("osascript")
        .args(["-e", &script])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!(
            "osascript hotkey failed; grant Accessibility permission"
        ))
    }
}

#[cfg(target_os = "macos")]
fn macos_cursor() -> Result<(i32, i32)> {
    use core_graphics::event::CGEvent;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| anyhow!("CGEventSource failed"))?;
    let ev = CGEvent::new(src).map_err(|_| anyhow!("CGEvent failed"))?;
    let p = ev.location();
    Ok((p.x as i32, p.y as i32))
}

#[cfg(target_os = "macos")]
fn macos_warp(x: i32, y: i32) -> Result<()> {
    use core_graphics::display::CGDisplay;
    use core_graphics::geometry::CGPoint;
    CGDisplay::warp_mouse_cursor_position(CGPoint::new(x as f64, y as f64))
        .map_err(|_| anyhow!("warp mouse failed"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_click(x: i32, y: i32, button: &str, clicks: u32) -> Result<()> {
    use core_graphics::event::{CGEvent, CGEventTapLocation, CGEventType, CGMouseButton};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;
    let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| anyhow!("CGEventSource failed"))?;
    let (down, up, btn) = match button.trim().to_lowercase().as_str() {
        "right" => (
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGMouseButton::Right,
        ),
        "middle" => (
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGMouseButton::Center,
        ),
        _ => (
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGMouseButton::Left,
        ),
    };
    let pt = CGPoint::new(x as f64, y as f64);
    for _ in 0..clicks.max(1) {
        let d = CGEvent::new_mouse_event(src.clone(), down, pt, btn)
            .map_err(|_| anyhow!("mouse down failed"))?;
        d.post(CGEventTapLocation::HID);
        let u = CGEvent::new_mouse_event(src.clone(), up, pt, btn)
            .map_err(|_| anyhow!("mouse up failed"))?;
        u.post(CGEventTapLocation::HID);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_scroll(delta_lines: i32) -> Result<()> {
    let script = format!(
        "tell application \"System Events\" to scroll {}",
        if delta_lines >= 0 { "up" } else { "down" }
    );
    let _ = std::process::Command::new("osascript")
        .args(["-e", &script])
        .status();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_vk_layout_independent() {
        assert_eq!(parse_vk("ctrl").unwrap().0, 0x11);
        assert_eq!(parse_vk("c").unwrap().0, b'C' as u16);
        assert_eq!(parse_vk("enter").unwrap().0, 0x0D);
    }
}
