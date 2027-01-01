//! Closest path to Windows UI Automation: window titles and geometry.
//! AT-SPI (Linux) and AXUIElement (Mac) trees are not wired; press/set_value click the
//! named window or fall back to a coordinate click.

use anyhow::{anyhow, Result};
use serde::Serialize;

use crate::safety::{is_sensitive_window, BlackoutRect};

#[derive(Debug, Clone, Serialize)]
pub struct UiElement {
    pub id: usize,
    pub name: String,
    pub control_type: String,
    pub automation_id: String,
    pub class_name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub cx: i32,
    pub cy: i32,
    pub enabled: bool,
    pub offscreen: bool,
    pub can_invoke: bool,
    pub can_value: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WindowSnapshot {
    pub hwnd: isize,
    pub title: String,
    pub elements: Vec<UiElement>,
}

#[derive(Clone)]
struct Win {
    hwnd: isize,
    title: String,
    class_name: String,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

fn list_windows() -> Result<Vec<Win>> {
    #[cfg(target_os = "linux")]
    {
        let x = crate::x11::X11::default()?;
        let raw = crate::x11::list_windows(&x)?;
        return Ok(raw
            .into_iter()
            .map(|(id, title, class, l, t, w, h)| Win {
                hwnd: id as isize,
                title,
                class_name: class,
                left: l as i32,
                top: t as i32,
                right: l as i32 + w as i32,
                bottom: t as i32 + h as i32,
            })
            .collect());
    }
    #[cfg(target_os = "macos")]
    {
        return macos_windows();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Ok(Vec::new())
}

pub fn sensitive_window_rects() -> Vec<BlackoutRect> {
    let Ok(wins) = list_windows() else {
        return Vec::new();
    };
    wins.into_iter()
        .filter_map(|w| {
            is_sensitive_window(&w.title, &w.class_name).map(|reason| BlackoutRect {
                hwnd: w.hwnd,
                left: w.left,
                top: w.top,
                right: w.right,
                bottom: w.bottom,
                reason: reason.to_string(),
            })
        })
        .collect()
}

fn snapshot_for(win: &Win, max_items: usize) -> WindowSnapshot {
    let el = UiElement {
        id: 1,
        name: win.title.clone(),
        control_type: "window".into(),
        automation_id: String::new(),
        class_name: win.class_name.clone(),
        left: win.left,
        top: win.top,
        right: win.right,
        bottom: win.bottom,
        cx: (win.left + win.right) / 2,
        cy: (win.top + win.bottom) / 2,
        enabled: true,
        offscreen: false,
        can_invoke: true,
        can_value: false,
    };
    WindowSnapshot {
        hwnd: win.hwnd,
        title: win.title.clone(),
        elements: vec![el].into_iter().take(max_items.max(1)).collect(),
    }
}

pub fn list_elements_for_hwnd(hwnd: isize, max_items: usize) -> Result<WindowSnapshot> {
    let wins = list_windows()?;
    let win = wins
        .iter()
        .find(|w| w.hwnd == hwnd)
        .ok_or_else(|| anyhow!("window {hwnd} not found"))?;
    Ok(snapshot_for(win, max_items))
}

pub fn list_foreground_elements(max_items: usize) -> Result<WindowSnapshot> {
    let wins = list_windows()?;
    let win = wins
        .last()
        .ok_or_else(|| anyhow!("no visible windows (UIA/AT-SPI/AX tree is not available)"))?;
    Ok(snapshot_for(win, max_items))
}

pub fn invoke_element_by_id(hwnd: isize, id: usize, max_items: usize) -> Result<UiElement> {
    let snap = list_elements_for_hwnd(hwnd, max_items.max(id + 1))?;
    let el = snap
        .elements
        .iter()
        .find(|e| e.id == id)
        .cloned()
        .ok_or_else(|| anyhow!("element #{id} not found"))?;
    crate::input::click_xy(el.cx, el.cy, "left", 1, true)?;
    Ok(el)
}

pub fn invoke_element_by_name(hwnd: isize, query: &str, max_items: usize) -> Result<UiElement> {
    let snap = if hwnd == 0 {
        list_foreground_elements(max_items)?
    } else {
        list_elements_for_hwnd(hwnd, max_items)?
    };
    let ql = query.trim().to_lowercase();
    let el = snap
        .elements
        .iter()
        .find(|e| e.name.to_lowercase().contains(&ql))
        .cloned()
        .ok_or_else(|| anyhow!("no element matching '{query}'"))?;
    crate::input::click_xy(el.cx, el.cy, "left", 1, true)?;
    Ok(el)
}

pub fn set_element_value(hwnd: isize, id: usize, text: &str, max_items: usize) -> Result<UiElement> {
    let el = invoke_element_by_id(hwnd, id, max_items)?;
    crate::input::type_unicode(text)?;
    Ok(el)
}

pub fn format_elements_compact(elements: &[UiElement]) -> String {
    let mut out = String::new();
    for e in elements {
        let label = if !e.name.is_empty() {
            e.name.as_str()
        } else if !e.automation_id.is_empty() {
            e.automation_id.as_str()
        } else {
            ""
        };
        if label.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "#{} {} \"{}\" @({},{}) [win]\n",
            e.id, e.control_type, label, e.cx, e.cy
        ));
    }
    out
}

pub fn find_window_by_title_substring(needle: &str) -> Option<isize> {
    let n = needle.to_lowercase();
    list_windows()
        .ok()?
        .into_iter()
        .find(|w| w.title.to_lowercase().contains(&n))
        .map(|w| w.hwnd)
}

#[cfg(target_os = "macos")]
fn macos_windows() -> Result<Vec<Win>> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_graphics::window::{
        copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements,
        kCGWindowListOptionOnScreenOnly,
    };

    let info = copy_window_info(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    )
    .ok_or_else(|| anyhow!("CGWindowListCopyWindowInfo failed"))?;
    let mut out = Vec::new();
    for item in info.iter() {
        let dict: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(*item as *const _) };
        let title = dict
            .find(CFString::from_static_string("kCGWindowName"))
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let owner = dict
            .find(CFString::from_static_string("kCGWindowOwnerName"))
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let num = dict
            .find(CFString::from_static_string("kCGWindowNumber"))
            .and_then(|v| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i64())
            .unwrap_or(0);
        if title.is_empty() && owner.is_empty() {
            continue;
        }
        out.push(Win {
            hwnd: num as isize,
            title: if title.is_empty() { owner.clone() } else { title },
            class_name: owner,
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        });
    }
    Ok(out)
}
