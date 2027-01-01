use anyhow::{anyhow, Result};
use serde::Serialize;
use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Descendants,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_InvokePatternId, UIA_ListItemControlTypeId,
    UIA_MenuItemControlTypeId, UIA_RadioButtonControlTypeId, UIA_TabItemControlTypeId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
};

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

fn ensure_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn automation() -> Result<IUIAutomation> {
    ensure_com();
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        Ok(uia)
    }
}

fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn control_type_name(id: i32) -> &'static str {
    if id == UIA_ButtonControlTypeId.0 {
        "button"
    } else if id == UIA_EditControlTypeId.0 {
        "edit"
    } else if id == UIA_HyperlinkControlTypeId.0 {
        "link"
    } else if id == UIA_MenuItemControlTypeId.0 {
        "menuitem"
    } else if id == UIA_ListItemControlTypeId.0 {
        "listitem"
    } else if id == UIA_TabItemControlTypeId.0 {
        "tab"
    } else if id == UIA_CheckBoxControlTypeId.0 {
        "checkbox"
    } else if id == UIA_RadioButtonControlTypeId.0 {
        "radio"
    } else if id == UIA_ComboBoxControlTypeId.0 {
        "combobox"
    } else if id == UIA_DocumentControlTypeId.0 {
        "document"
    } else {
        "control"
    }
}

fn interactive_condition(
    uia: &IUIAutomation,
) -> Result<windows::Win32::UI::Accessibility::IUIAutomationCondition> {
    let ids = [
        UIA_ButtonControlTypeId.0,
        UIA_EditControlTypeId.0,
        UIA_HyperlinkControlTypeId.0,
        UIA_MenuItemControlTypeId.0,
        UIA_ListItemControlTypeId.0,
        UIA_TabItemControlTypeId.0,
        UIA_CheckBoxControlTypeId.0,
        UIA_RadioButtonControlTypeId.0,
        UIA_ComboBoxControlTypeId.0,
        UIA_DocumentControlTypeId.0,
    ];
    unsafe {
        let mut cond =
            uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(ids[0]))?;
        for &ct in &ids[1..] {
            let next =
                uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(ct))?;
            cond = uia.CreateOrCondition(&cond, &next)?;
        }
        Ok(cond)
    }
}

pub fn list_elements_for_hwnd(hwnd: isize, max_items: usize) -> Result<WindowSnapshot> {
    let uia = automation()?;
    let target = HWND(hwnd as *mut _);
    let title = window_title(target);
    let (elements, _) = collect_elements(&uia, target, max_items)?;
    Ok(WindowSnapshot {
        hwnd,
        title,
        elements,
    })
}

pub fn list_foreground_elements(max_items: usize) -> Result<WindowSnapshot> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() || hwnd.0.is_null() {
        return Err(anyhow!("no foreground window"));
    }
    list_elements_for_hwnd(hwnd.0 as isize, max_items)
}

fn collect_elements(
    uia: &IUIAutomation,
    hwnd: HWND,
    max_items: usize,
) -> Result<(Vec<UiElement>, Vec<IUIAutomationElement>)> {
    unsafe {
        let root = uia.ElementFromHandle(hwnd)?;
        let cond = interactive_condition(uia)?;
        let arr = root.FindAll(TreeScope_Descendants, &cond)?;
        let len = arr.Length()?;
        let mut items = Vec::new();
        let mut raw = Vec::new();
        for i in 0..len {
            if items.len() >= max_items {
                break;
            }
            let el = match arr.GetElement(i) {
                Ok(e) => e,
                Err(_) => continue,
            };
            let offscreen = el
                .CurrentIsOffscreen()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let rect = match el.CurrentBoundingRectangle() {
                Ok(r) => r,
                Err(_) => continue,
            };
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            if offscreen || w <= 1 || h <= 1 {
                continue;
            }
            let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            let auto_id = el
                .CurrentAutomationId()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let class_name = el
                .CurrentClassName()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let ct = el.CurrentControlType().map(|c| c.0).unwrap_or(0);
            let enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            let can_invoke = el
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .is_ok();
            let can_value = el
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .is_ok();

            let id = items.len() + 1;
            items.push(UiElement {
                id,
                name: name.chars().take(80).collect(),
                control_type: control_type_name(ct).to_string(),
                automation_id: auto_id.chars().take(60).collect(),
                class_name: class_name.chars().take(60).collect(),
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
                cx: (rect.left + rect.right) / 2,
                cy: (rect.top + rect.bottom) / 2,
                enabled,
                offscreen,
                can_invoke,
                can_value,
            });
            raw.push(el);
        }
        Ok((items, raw))
    }
}

/// Press an element `#N` (1-based) in the given window using UIA Invoke/Toggle/Focus —
/// does NOT move the physical mouse cursor!
pub fn invoke_element_by_id(hwnd: isize, id: usize, max_items: usize) -> Result<UiElement> {
    if id == 0 {
        return Err(anyhow!("element id is 1-based"));
    }
    let uia = automation()?;
    let (items, raw) = collect_elements(&uia, HWND(hwnd as *mut _), max_items.max(id + 10))?;
    let idx = id - 1;
    let info = items.get(idx).cloned().ok_or_else(|| {
        anyhow!(
            "element #{id} not found (window has {} elements)",
            items.len()
        )
    })?;
    let el = &raw[idx];
    unsafe {
        if let Ok(inv) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            inv.Invoke()?;
            return Ok(info);
        }
        if let Ok(tog) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            tog.Toggle()?;
            return Ok(info);
        }
        // Fallback: focus element so Enter/Space works without stealing mouse.
        el.SetFocus()?;
        Ok(info)
    }
}

/// Press the first element whose Name contains `query` (case-insensitive) via UIA without moving mouse.
pub fn invoke_element_by_name(hwnd: isize, query: &str, max_items: usize) -> Result<UiElement> {
    let ql = query.trim().to_lowercase();
    if ql.is_empty() {
        return Err(anyhow!("empty element name"));
    }
    let uia = automation()?;
    let (items, raw) = collect_elements(&uia, HWND(hwnd as *mut _), max_items)?;
    let (idx, info) = items
        .iter()
        .enumerate()
        .find(|(_, e)| e.name.to_lowercase() == ql)
        .or_else(|| {
            items
                .iter()
                .enumerate()
                .find(|(_, e)| e.name.to_lowercase().contains(&ql))
        })
        .ok_or_else(|| anyhow!("no UIA element matching '{query}'"))?;
    let el = &raw[idx];
    unsafe {
        if let Ok(inv) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            inv.Invoke()?;
            return Ok(info.clone());
        }
        if let Ok(tog) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            tog.Toggle()?;
            return Ok(info.clone());
        }
        el.SetFocus()?;
        Ok(info.clone())
    }
}

/// Set text on a UIA element `#N` (ValuePattern) without touching mouse/clipboard.
pub fn set_element_value(
    hwnd: isize,
    id: usize,
    text: &str,
    max_items: usize,
) -> Result<UiElement> {
    let uia = automation()?;
    let (items, raw) = collect_elements(&uia, HWND(hwnd as *mut _), max_items.max(id + 10))?;
    let idx = id
        .checked_sub(1)
        .ok_or_else(|| anyhow!("element id is 1-based"))?;
    let info = items
        .get(idx)
        .cloned()
        .ok_or_else(|| anyhow!("element #{id} not found"))?;
    let el = &raw[idx];
    unsafe {
        let val = el
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .map_err(|_| anyhow!("element #{id} does not support ValuePattern"))?;
        val.SetValue(&BSTR::from(text))?;
        Ok(info)
    }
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
        let inv = if e.can_invoke {
            " [inv]"
        } else if e.can_value {
            " [val]"
        } else {
            ""
        };
        out.push_str(&format!(
            "#{} {} \"{}\" @({},{}){}\n",
            e.id, e.control_type, label, e.cx, e.cy, inv
        ));
    }
    out
}

pub fn find_window_by_title_substring(needle: &str) -> Option<isize> {
    use windows::Win32::Foundation::{BOOL, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, IsWindowVisible};
    struct Ctx {
        needle: String,
        found: Option<isize>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let t = window_title(hwnd).to_lowercase();
        if !t.is_empty() && t.contains(&ctx.needle) {
            ctx.found = Some(hwnd.0 as isize);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        needle: needle.to_lowercase(),
        found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.found
}
