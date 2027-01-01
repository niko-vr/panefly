//! Isolated agent desktop (`CreateDesktopW`) with its own window space, own virtual cursor,
//! own focus, own internal clipboard, PrintWindow canvas capture, UIA/Win32 element actions,
//! and window-targeted input (`WM_CHAR`, `WM_LBUTTONDOWN/UP`, `EM_*`).
//!
//! NEVER calls `SwitchDesktop`, `SendInput`, or `SetCursorPos` on the user's desktop,
//! so the user's screen, mouse, keyboard, focus, and clipboard are never hijacked.

use crate::safety::KillSwitch;
use anyhow::{anyhow, Result};
use serde::Serialize;
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    ScreenToClient, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::Storage::Xps::PrintWindow;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, EnumDesktopWindows, GetThreadDesktop, SetThreadDesktop,
    DESKTOP_CONTROL_FLAGS, HDESK,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentThreadId, OpenProcess, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_SUSPENDED, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_MENU, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
    SendMessageTimeoutW, SendMessageW, SetWindowPos, BM_CLICK, HTCLOSE, HWND_TOP, SMTO_ABORTIFHUNG,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNORMAL, WM_CHAR, WM_CLOSE, WM_GETTEXT,
    WM_GETTEXTLENGTH, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETTEXT,
};

use crate::capture::{fast_frame_hash, CaptureMeta, RawFrame};
use crate::input::parse_vk;
use crate::job::{desktop_job_name, Job};
use crate::safety::is_sensitive_window;
use crate::uia::{
    invoke_element_by_id, invoke_element_by_name, list_elements_for_hwnd, set_element_value,
    UiElement, WindowSnapshot,
};

const DESKTOP_ALL_ACCESS: u32 = 0x01FF;
const BROWSER_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const HOTKEY_SETTLE: Duration = Duration::from_millis(120);
/// Typing ends before the caller gives up on the reply, so nothing is typed behind its back.
const TYPING_BUDGET: Duration = Duration::from_secs(12);
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;
const MK_MBUTTON: usize = 0x0010;

#[derive(Debug, Clone, Serialize)]
pub struct SandboxWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
    pub sensitive: bool,
    pub focused: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SandboxStatus {
    pub active: bool,
    pub desktop_name: String,
    pub width: u32,
    pub height: u32,
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub focused_hwnd: Option<isize>,
    pub focused_child: Option<isize>,
    pub launched_pids: Vec<u32>,
    pub window_count: usize,
    pub process_count: usize,
    pub internal_clipboard_len: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SandboxLaunchResult {
    pub pid: u32,
    pub desktop_path: String,
    pub hwnd: Option<isize>,
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

enum Req {
    Status(Sender<Result<SandboxStatus>>),
    ListWindows(Sender<Result<Vec<SandboxWindow>>>),
    Launch {
        exe: String,
        args: Vec<String>,
        cwd: Option<String>,
        wait_window_ms: u64,
        reply: Sender<Result<SandboxLaunchResult>>,
    },
    Capture(Sender<Result<RawFrame>>),
    MoveCursor {
        x: i32,
        y: i32,
        reply: Sender<Result<(i32, i32)>>,
    },
    GuideCircle {
        x: i32,
        y: i32,
        radius: i32,
        reply: Sender<Result<()>>,
    },
    ClickXy {
        x: i32,
        y: i32,
        button: String,
        clicks: u32,
        reply: Sender<Result<SandboxWindow>>,
    },
    TypeText {
        text: String,
        hwnd: Option<isize>,
        reply: Sender<Result<(isize, usize)>>,
    },
    Hotkey {
        combo: String,
        hwnd: Option<isize>,
        reply: Sender<Result<String>>,
    },
    Scroll {
        delta_lines: i32,
        x: Option<i32>,
        y: Option<i32>,
        reply: Sender<Result<isize>>,
    },
    ReadText {
        hwnd: Option<isize>,
        reply: Sender<Result<(isize, String)>>,
    },
    Elements {
        hwnd: Option<isize>,
        max_items: usize,
        reply: Sender<Result<(WindowSnapshot, String)>>,
    },
    PressElement {
        hwnd: Option<isize>,
        id: Option<usize>,
        name: Option<String>,
        reply: Sender<Result<(UiElement, String)>>,
    },
    SetValue {
        hwnd: Option<isize>,
        id: usize,
        text: String,
        reply: Sender<Result<(UiElement, String)>>,
    },
    MoveWindow {
        hwnd: isize,
        x: i32,
        y: i32,
        width: Option<i32>,
        height: Option<i32>,
        reply: Sender<Result<()>>,
    },
    /// Lets browsers save their state before their processes are ended.
    CloseBrowsers(Sender<Result<()>>),
    Stop(Sender<Result<Vec<u32>>>),
}

/// Handle to the isolated hidden Win32 desktop owned by a dedicated worker thread.
pub struct Sandbox {
    desktop_name: String,
    tx: Option<Sender<(Req, bool)>>,
    worker: Option<JoinHandle<()>>,
    job: Arc<Job>,
    /// One per `sandbox exec` command: it cannot join the desktop job from inside another job.
    exec_jobs: Vec<Job>,
    /// Set while the user's own input is being forwarded.
    by_user: Cell<bool>,
}

/// Answers an agent's action with the stop's refusal; other requests come back.
fn refuse_action(req: Req, ks: &KillSwitch) -> Option<Req> {
    fn refuse<T>(reply: Sender<Result<T>>, ks: &KillSwitch) {
        let _ = reply.send(Err(anyhow!(ks.refusal())));
    }
    match req {
        Req::Launch { reply, .. } => refuse(reply, ks),
        Req::ClickXy { reply, .. } => refuse(reply, ks),
        Req::TypeText { reply, .. } => refuse(reply, ks),
        Req::Hotkey { reply, .. } => refuse(reply, ks),
        Req::Scroll { reply, .. } => refuse(reply, ks),
        Req::PressElement { reply, .. } => refuse(reply, ks),
        Req::SetValue { reply, .. } => refuse(reply, ks),
        other => return Some(other),
    }
    None
}

/// Only panefly's own desktops: "Default" would be the user's real one.
fn check_desktop_name(name: &str) -> Result<()> {
    let ok = name.starts_with("Panefly")
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Err(anyhow!(
            "refused: desktop name '{name}' must start with 'Panefly' and use only letters, digits, '-' and '_'"
        ));
    }
    Ok(())
}

impl Sandbox {
    pub fn start(name: &str, width: u32, height: u32) -> Result<Self> {
        let name = if name.trim().is_empty() {
            "PaneflyAgent".to_string()
        } else {
            name.trim().to_string()
        };
        check_desktop_name(&name)?;
        let w = width.clamp(640, 3840);
        let h = height.clamp(480, 2160);
        let (tx, rx) = mpsc::channel::<(Req, bool)>();
        let (init_tx, init_rx) = mpsc::channel::<Result<Arc<Job>>>();
        let name_t = name.clone();
        let worker = std::thread::Builder::new()
            .name("panefly-sandbox".to_string())
            .spawn(move || {
                sandbox_worker(name_t, w, h, rx, init_tx);
            })?;

        match init_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(job)) => Ok(Self {
                desktop_name: name,
                tx: Some(tx),
                worker: Some(worker),
                job,
                exec_jobs: Vec::new(),
                by_user: Cell::new(false),
            }),
            Ok(Err(e)) => {
                let _ = worker.join();
                Err(e)
            }
            Err(_) => Err(anyhow!("timed out initializing isolated desktop")),
        }
    }

    pub fn desktop_name(&self) -> &str {
        &self.desktop_name
    }

    fn send<T>(&self, make: impl FnOnce(Sender<Result<T>>) -> Req) -> Result<T> {
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| anyhow!("sandbox desktop is stopped"))?;
        let (rtx, rrx) = mpsc::channel();
        tx.send((make(rtx), self.by_user.get()))
            .map_err(|_| anyhow!("sandbox worker thread exited"))?;
        rrx.recv_timeout(Duration::from_secs(15))
            .map_err(|_| anyhow!("sandbox operation timed out"))?
    }

    /// Runs `f` as the user's input or as an agent's. An emergency stop blocks only the latter.
    pub fn acting<T>(&self, by_user: bool, f: impl FnOnce(&Self) -> T) -> T {
        self.by_user.set(by_user);
        let result = f(self);
        self.by_user.set(false);
        result
    }

    pub fn status(&self) -> Result<SandboxStatus> {
        let mut status: SandboxStatus = self.send(Req::Status)?;
        status.process_count += self.exec_jobs.iter().map(|j| j.pids().len()).sum::<usize>();
        Ok(status)
    }

    /// Processes on the desktop, counted without asking the worker, which may be hung.
    pub fn process_count(&self) -> usize {
        self.job.pids().len() + self.exec_jobs.iter().map(|j| j.pids().len()).sum::<usize>()
    }

    /// Takes over the job of a command started by another process, so that stop ends it too.
    pub fn adopt(&mut self, job: Job) {
        self.exec_jobs.retain(|j| !j.pids().is_empty());
        self.exec_jobs.push(job);
    }

    pub fn list_windows(&self) -> Result<Vec<SandboxWindow>> {
        self.send(Req::ListWindows)
    }

    pub fn launch(
        &self,
        exe: String,
        args: Vec<String>,
        cwd: Option<String>,
        wait_window_ms: u64,
    ) -> Result<SandboxLaunchResult> {
        self.send(|reply| Req::Launch {
            exe,
            args,
            cwd,
            wait_window_ms,
            reply,
        })
    }

    pub fn capture(&self) -> Result<RawFrame> {
        self.send(Req::Capture)
    }

    pub fn move_cursor(&self, x: i32, y: i32) -> Result<(i32, i32)> {
        self.send(|reply| Req::MoveCursor { x, y, reply })
    }

    pub fn guide_circle(&self, x: i32, y: i32, radius: i32) -> Result<()> {
        self.send(|reply| Req::GuideCircle {
            x,
            y,
            radius,
            reply,
        })
    }

    pub fn click_xy(&self, x: i32, y: i32, button: &str, clicks: u32) -> Result<SandboxWindow> {
        let btn = button.to_string();
        self.send(|reply| Req::ClickXy {
            x,
            y,
            button: btn,
            clicks,
            reply,
        })
    }

    pub fn type_text(&self, text: &str, hwnd: Option<isize>) -> Result<(isize, usize)> {
        let t = text.to_string();
        self.send(|reply| Req::TypeText {
            text: t,
            hwnd,
            reply,
        })
    }

    pub fn hotkey(&self, combo: &str, hwnd: Option<isize>) -> Result<String> {
        let c = combo.to_string();
        self.send(|reply| Req::Hotkey {
            combo: c,
            hwnd,
            reply,
        })
    }

    pub fn scroll(&self, delta_lines: i32, x: Option<i32>, y: Option<i32>) -> Result<isize> {
        self.send(|reply| Req::Scroll {
            delta_lines,
            x,
            y,
            reply,
        })
    }

    pub fn read_text(&self, hwnd: Option<isize>) -> Result<(isize, String)> {
        self.send(|reply| Req::ReadText { hwnd, reply })
    }

    pub fn elements(
        &self,
        hwnd: Option<isize>,
        max_items: usize,
    ) -> Result<(WindowSnapshot, String)> {
        self.send(|reply| Req::Elements {
            hwnd,
            max_items,
            reply,
        })
    }

    pub fn press_element(
        &self,
        hwnd: Option<isize>,
        id: Option<usize>,
        name: Option<String>,
    ) -> Result<(UiElement, String)> {
        self.send(|reply| Req::PressElement {
            hwnd,
            id,
            name,
            reply,
        })
    }

    pub fn set_value(
        &self,
        hwnd: Option<isize>,
        id: usize,
        text: &str,
    ) -> Result<(UiElement, String)> {
        let t = text.to_string();
        self.send(|reply| Req::SetValue {
            hwnd,
            id,
            text: t,
            reply,
        })
    }

    pub fn move_window(&self, hwnd: isize, x: i32, y: i32) -> Result<()> {
        self.send(|reply| Req::MoveWindow {
            hwnd,
            x,
            y,
            width: None,
            height: None,
            reply,
        })
    }

    pub fn set_window_bounds(
        &self,
        hwnd: isize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<()> {
        self.send(|reply| Req::MoveWindow {
            hwnd,
            x,
            y,
            width: Some(width),
            height: Some(height),
            reply,
        })
    }

    pub fn stop(mut self) -> Vec<u32> {
        self.shut_down()
    }

    fn shut_down(&mut self) -> Vec<u32> {
        let Some(tx) = self.tx.take() else {
            return Vec::new();
        };
        let (rtx, rrx) = mpsc::channel();
        if tx.send((Req::CloseBrowsers(rtx), false)).is_ok() {
            let _ = rrx.recv_timeout(BROWSER_CLOSE_TIMEOUT + Duration::from_secs(1));
        }
        // Processes first: a hung window blocks the worker until its process ends.
        let mut terminated = self.job.terminate();
        for job in self.exec_jobs.drain(..) {
            terminated.extend(job.terminate());
        }
        let (rtx, rrx) = mpsc::channel();
        let mut finished = true;
        if tx.send((Req::Stop(rtx), false)).is_ok() {
            match rrx.recv_timeout(Duration::from_secs(12)) {
                Ok(Ok(rest)) => terminated.extend(rest),
                Err(RecvTimeoutError::Timeout) => finished = false,
                _ => {}
            }
        }
        // A worker that is still stuck is left behind rather than waited for.
        if let Some(w) = self.worker.take() {
            if finished {
                let _ = w.join();
            }
        }
        terminated
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.shut_down();
    }
}

struct WorkerState {
    name: String,
    hdesk: HDESK,
    orig_hdesk: HDESK,
    width: u32,
    height: u32,
    cursor_x: i32,
    cursor_y: i32,
    guide_ring: Option<(i32, i32, i32)>,
    focused_hwnd: Option<isize>,
    focused_child: Option<isize>,
    launched_pids: Vec<u32>,
    clipboard_local: String,
    job: Arc<Job>,
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn get_win_title(hwnd: HWND) -> String {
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

fn get_win_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf);
        if n > 0 {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            String::new()
        }
    }
}

fn is_ignored_window_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "IME"
            | "MSCTFIME UI"
            | "Default IME"
            | "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "tooltips_class32"
            | "UAC_InputIndicatorOverlayWnd"
            | "UAC Input Indicator"
    )
}

fn enum_sandbox_windows(hdesk: HDESK, focused_hwnd: Option<isize>) -> Vec<SandboxWindow> {
    struct Ctx {
        focused: Option<isize>,
        out: Vec<SandboxWindow>,
    }

    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let class_name = get_win_class(hwnd);
        if is_ignored_window_class(&class_name) {
            return BOOL(1);
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return BOOL(1);
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w <= 2 || h <= 2 {
            return BOOL(1);
        }
        let title = get_win_title(hwnd);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let sensitive = is_sensitive_window(&title, &class_name).is_some();
        let h_raw = hwnd.0 as isize;
        ctx.out.push(SandboxWindow {
            hwnd: h_raw,
            pid,
            title,
            class_name,
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
            width: w,
            height: h,
            sensitive,
            focused: ctx.focused == Some(h_raw),
        });
        BOOL(1)
    }

    let mut ctx = Ctx {
        focused: focused_hwnd,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumDesktopWindows(hdesk, Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.out
}

fn enum_child_hwnds(parent: HWND) -> Vec<HWND> {
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam.0 as *mut Vec<HWND>);
        out.push(hwnd);
        BOOL(1)
    }
    let mut out = Vec::new();
    unsafe {
        let _ = EnumChildWindows(parent, Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn is_valid_hwnd(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(HWND(hwnd as *mut _)).as_bool() }
}

fn find_child_at_point(top: HWND, screen_x: i32, screen_y: i32) -> HWND {
    let mut best = top;
    let mut best_area = i64::MAX;
    for child in enum_child_hwnds(top) {
        if !unsafe { IsWindowVisible(child).as_bool() } {
            continue;
        }
        let mut r = RECT::default();
        if unsafe { GetWindowRect(child, &mut r).is_ok() } {
            if screen_x >= r.left && screen_x < r.right && screen_y >= r.top && screen_y < r.bottom
            {
                let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                if area > 0 && area < best_area {
                    best_area = area;
                    best = child;
                }
            }
        }
    }
    best
}

fn is_edit_class(cls: &str) -> bool {
    let c = cls.to_lowercase();
    c == "edit" || c.contains("richedit") || c.contains("scintilla")
}

fn find_editable_child(top: HWND) -> Option<HWND> {
    let mut fallback = None;
    for child in enum_child_hwnds(top) {
        if !unsafe { IsWindowVisible(child).as_bool() } {
            continue;
        }
        let cls = get_win_class(child);
        if is_edit_class(&cls) {
            return Some(child);
        }
        if fallback.is_none() && cls.to_lowercase().contains("text") {
            fallback = Some(child);
        }
    }
    fallback
}

fn win32_list_elements(top: HWND, max_items: usize) -> Vec<UiElement> {
    let mut items = Vec::new();
    for child in enum_child_hwnds(top) {
        if items.len() >= max_items {
            break;
        }
        if !unsafe { IsWindowVisible(child).as_bool() } {
            continue;
        }
        let cls = get_win_class(child);
        let name = get_win_title(child);
        let mut r = RECT::default();
        if unsafe { GetWindowRect(child, &mut r).is_err() } {
            continue;
        }
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w <= 1 || h <= 1 {
            continue;
        }
        let cl = cls.to_lowercase();
        let (ct, can_inv, can_val) = if cl == "button" {
            ("button", true, false)
        } else if is_edit_class(&cls) {
            ("edit", false, true)
        } else if cl == "static" {
            ("control", false, false)
        } else if cl == "combobox" {
            ("combobox", false, true)
        } else if cl == "listbox" {
            ("listitem", false, false)
        } else {
            continue;
        };
        if name.is_empty() && ct == "control" {
            continue;
        }
        items.push(UiElement {
            id: items.len() + 1,
            name: name.chars().take(80).collect(),
            control_type: ct.to_string(),
            automation_id: format!("hwnd:{}", child.0 as isize),
            class_name: cls,
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
            cx: (r.left + r.right) / 2,
            cy: (r.top + r.bottom) / 2,
            enabled: true,
            offscreen: false,
            can_invoke: can_inv,
            can_value: can_val,
        });
    }
    items
}

fn win32_find_child_hwnds(top: HWND, max_items: usize) -> Vec<(UiElement, HWND)> {
    let mut items = Vec::new();
    for child in enum_child_hwnds(top) {
        if items.len() >= max_items {
            break;
        }
        if !unsafe { IsWindowVisible(child).as_bool() } {
            continue;
        }
        let cls = get_win_class(child);
        let name = get_win_title(child);
        let mut r = RECT::default();
        if unsafe { GetWindowRect(child, &mut r).is_err() } {
            continue;
        }
        if r.right - r.left <= 1 || r.bottom - r.top <= 1 {
            continue;
        }
        let cl = cls.to_lowercase();
        let (ct, can_inv, can_val) = if cl == "button" {
            ("button", true, false)
        } else if is_edit_class(&cls) {
            ("edit", false, true)
        } else if cl == "static" {
            ("control", false, false)
        } else if cl == "combobox" {
            ("combobox", false, true)
        } else if cl == "listbox" {
            ("listitem", false, false)
        } else {
            continue;
        };
        if name.is_empty() && ct == "control" {
            continue;
        }
        items.push((
            UiElement {
                id: items.len() + 1,
                name: name.chars().take(80).collect(),
                control_type: ct.to_string(),
                automation_id: format!("hwnd:{}", child.0 as isize),
                class_name: cls,
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                cx: (r.left + r.right) / 2,
                cy: (r.top + r.bottom) / 2,
                enabled: true,
                offscreen: false,
                can_invoke: can_inv,
                can_value: can_val,
            },
            child,
        ));
    }
    items
}

fn read_window_text(target: HWND) -> String {
    unsafe {
        let len = SendMessageW(target, WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0)).0;
        if len <= 0 {
            return String::new();
        }
        let cap = (len as usize).min(1_048_576) + 1;
        let mut buf = vec![0u16; cap];
        let copied = SendMessageW(
            target,
            WM_GETTEXT,
            WPARAM(cap),
            LPARAM(buf.as_mut_ptr() as isize),
        )
        .0;
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

fn send_wm_char_text(target: HWND, text: &str, stop: Option<&KillSwitch>) -> usize {
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_ABORTIFHUNG};
    let mut count = 0usize;
    let started = Instant::now();
    unsafe {
        let mut _res = 0usize;
        for ch in text.chars() {
            if started.elapsed() > TYPING_BUDGET || stop.is_some_and(KillSwitch::is_stopped) {
                break;
            }
            if ch == '\n' {
                let _ = SendMessageTimeoutW(
                    target,
                    WM_CHAR,
                    WPARAM('\r' as usize),
                    LPARAM(1),
                    SMTO_ABORTIFHUNG,
                    200,
                    Some(&mut _res),
                );
                let _ = SendMessageTimeoutW(
                    target,
                    WM_CHAR,
                    WPARAM('\n' as usize),
                    LPARAM(1),
                    SMTO_ABORTIFHUNG,
                    200,
                    Some(&mut _res),
                );
                count += 1;
                continue;
            }
            let mut units = [0u16; 2];
            let delivered = ch.encode_utf16(&mut units).iter().all(|u| {
                // A busy window gets time to take the character; one that never does ends the
                // typing here instead of losing it silently.
                SendMessageTimeoutW(
                    target,
                    WM_CHAR,
                    WPARAM(*u as usize),
                    LPARAM(1),
                    SMTO_ABORTIFHUNG,
                    2000,
                    Some(&mut _res),
                )
                .0 != 0
            });
            if !delivered {
                break;
            }
            count += 1;
        }
    }
    count
}

fn send_edit_replace_sel(target: HWND, text: &str) {
    let w = wide_nul(text);
    unsafe {
        let _ = SendMessageW(
            target,
            EM_REPLACESEL,
            WPARAM(1),
            LPARAM(w.as_ptr() as isize),
        );
    }
}

fn draw_cursor_bgra(canvas: &mut [u8], cw: i32, ch: i32, cx: i32, cy: i32) {
    // Crisp cyan-blue agent pointer arrow with white outline (14x20 px).
    const ARROW: [&str; 18] = [
        "W.................",
        "WW................",
        "WBW...............",
        "WBBW..............",
        "WBBBW.............",
        "WBBBBW............",
        "WBBBBBW...........",
        "WBBBBBBW..........",
        "WBBBBBBBW.........",
        "WBBBBBBBBW........",
        "WBBBBBBBBBWW......",
        "WBBBBBWWWWWW......",
        "WBBWBBW...........",
        "WBW.WBBW..........",
        "WW..WBBW..........",
        "W....WBBW.........",
        ".....WBBW.........",
        "......WW..........",
    ];
    for (dy, row) in ARROW.iter().enumerate() {
        let y = cy + dy as i32;
        if y < 0 || y >= ch {
            continue;
        }
        for (dx, ch_px) in row.bytes().enumerate() {
            let x = cx + dx as i32;
            if x < 0 || x >= cw || ch_px == b'.' {
                continue;
            }
            let off = ((y * cw + x) * 4) as usize;
            if ch_px == b'W' {
                canvas[off] = 255;
                canvas[off + 1] = 255;
                canvas[off + 2] = 255;
                canvas[off + 3] = 255;
            } else {
                // Bright sky-blue (#2EA0FF) in BGRA
                canvas[off] = 255;
                canvas[off + 1] = 160;
                canvas[off + 2] = 46;
                canvas[off + 3] = 255;
            }
        }
    }
}

fn draw_ring_bgra(canvas: &mut [u8], cw: i32, ch: i32, cx: i32, cy: i32, radius: i32) {
    let r = radius.clamp(12, 240);
    let thick = 4.0f32;
    let outer = r as f32 + thick * 0.5;
    let inner = (r as f32 - thick * 0.5).max(0.0);
    let x0 = (cx - r - 4).max(0);
    let x1 = (cx + r + 4).min(cw - 1);
    let y0 = (cy - r - 4).max(0);
    let y1 = (cy + r + 4).min(ch - 1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = (x - cx) as f32;
            let dy = (y - cy) as f32;
            let d = (dx * dx + dy * dy).sqrt();
            if d >= inner && d <= outer {
                let off = ((y * cw + x) * 4) as usize;
                canvas[off] = 255;
                canvas[off + 1] = 160;
                canvas[off + 2] = 46;
                canvas[off + 3] = 255;
            }
        }
    }
}

fn capture_canvas(state: &WorkerState) -> Result<RawFrame> {
    let t0 = Instant::now();
    let w = state.width as i32;
    let h = state.height as i32;

    // EnumDesktopWindows returns top-to-bottom z-order; reverse to paint bottom-to-top.
    let mut wins = enum_sandbox_windows(state.hdesk, state.focused_hwnd);
    wins.reverse();

    unsafe {
        let hdc_screen = GetDC(None);
        let hdc_canvas = CreateCompatibleDC(hdc_screen);
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h; // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbm_canvas = CreateDIBSection(hdc_canvas, &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old_canvas = SelectObject(hdc_canvas, hbm_canvas);

        if bits.is_null() {
            SelectObject(hdc_canvas, old_canvas);
            let _ = DeleteObject(hbm_canvas);
            let _ = DeleteDC(hdc_canvas);
            ReleaseDC(None, hdc_screen);
            return Err(anyhow!("CreateDIBSection returned null buffer"));
        }

        let buf_len = (w * h * 4) as usize;
        let canvas_bgra = std::slice::from_raw_parts_mut(bits as *mut u8, buf_len);
        // Clean dark slate background (#141820) so it's clearly the agent's own screen.
        for px in canvas_bgra.chunks_exact_mut(4) {
            px[0] = 0x20; // B
            px[1] = 0x18; // G
            px[2] = 0x14; // R
            px[3] = 0xFF;
        }

        let mut blackouts = Vec::new();
        for win in &wins {
            if win.width <= 0 || win.height <= 0 {
                continue;
            }
            if win.sensitive {
                let x0 = win.left.clamp(0, w);
                let y0 = win.top.clamp(0, h);
                let x1 = win.right.clamp(0, w);
                let y1 = win.bottom.clamp(0, h);
                for y in y0..y1 {
                    let s = (y * w + x0) as usize * 4;
                    let e = (y * w + x1) as usize * 4;
                    if e <= buf_len {
                        canvas_bgra[s..e].fill(0);
                    }
                }
                blackouts.push(crate::safety::BlackoutRect {
                    hwnd: win.hwnd,
                    left: x0,
                    top: y0,
                    right: x1,
                    bottom: y1,
                    reason: "sensitive_window".to_string(),
                });
                continue;
            }

            let ww = win.width.min(w * 2);
            let wh = win.height.min(h * 2);
            let hdc_win = CreateCompatibleDC(hdc_screen);
            let mut wbi = BITMAPINFO::default();
            wbi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            wbi.bmiHeader.biWidth = ww;
            wbi.bmiHeader.biHeight = -wh;
            wbi.bmiHeader.biPlanes = 1;
            wbi.bmiHeader.biBitCount = 32;
            wbi.bmiHeader.biCompression = BI_RGB.0;
            let mut wbits: *mut c_void = std::ptr::null_mut();
            if let Ok(hbm_win) =
                CreateDIBSection(hdc_win, &wbi, DIB_RGB_COLORS, &mut wbits, None, 0)
            {
                let old_win = SelectObject(hdc_win, hbm_win);
                let hwnd = HWND(win.hwnd as *mut _);
                let ok_full = PrintWindow(
                    hwnd,
                    hdc_win,
                    windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT),
                )
                .as_bool();
                if !ok_full {
                    let _ = PrintWindow(
                        hwnd,
                        hdc_win,
                        windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(0),
                    );
                }
                let _ = BitBlt(
                    hdc_canvas, win.left, win.top, ww, wh, hdc_win, 0, 0, SRCCOPY,
                );
                SelectObject(hdc_win, old_win);
                let _ = DeleteObject(hbm_win);
            }
            let _ = DeleteDC(hdc_win);
        }

        if let Some((gx, gy, gr)) = state.guide_ring {
            draw_ring_bgra(canvas_bgra, w, h, gx, gy, gr);
        }
        draw_cursor_bgra(canvas_bgra, w, h, state.cursor_x, state.cursor_y);

        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for i in 0..(w * h) as usize {
            rgb[i * 3] = canvas_bgra[i * 4 + 2];
            rgb[i * 3 + 1] = canvas_bgra[i * 4 + 1];
            rgb[i * 3 + 2] = canvas_bgra[i * 4];
        }

        SelectObject(hdc_canvas, old_canvas);
        let _ = DeleteObject(hbm_canvas);
        let _ = DeleteDC(hdc_canvas);
        ReleaseDC(None, hdc_screen);

        let hash = fast_frame_hash(&rgb);
        let meta = CaptureMeta {
            backend: format!("sandbox_desktop:{}", state.name),
            dxgi_note: Some(format!(
                "windows={} cursor=({},{}) focused={:?}",
                wins.len(),
                state.cursor_x,
                state.cursor_y,
                state.focused_hwnd
            )),
            width: state.width,
            height: state.height,
            monitor_index: 99,
            monitor_left: 0,
            monitor_top: 0,
            capture_ms: t0.elapsed().as_secs_f64() * 1000.0,
            blackout_count: blackouts.len(),
            blackouts,
            frame_hash: hash,
        };
        Ok(RawFrame {
            width: state.width,
            height: state.height,
            rgb,
            meta,
        })
    }
}

fn resolve_target_hwnd(state: &WorkerState, explicit: Option<isize>) -> Option<isize> {
    if let Some(h) = explicit {
        if is_valid_hwnd(h) {
            return Some(h);
        }
    }
    if let Some(h) = state.focused_hwnd {
        if is_valid_hwnd(h) {
            return Some(h);
        }
    }
    enum_sandbox_windows(state.hdesk, state.focused_hwnd)
        .first()
        .map(|w| w.hwnd)
}

fn resolve_text_target(state: &WorkerState, explicit: Option<isize>) -> Result<HWND> {
    if let Some(h) = explicit {
        if is_valid_hwnd(h) {
            let hwnd = HWND(h as *mut _);
            if is_edit_class(&get_win_class(hwnd)) {
                return Ok(hwnd);
            }
            if let Some(ed) = find_editable_child(hwnd) {
                return Ok(ed);
            }
            return Ok(hwnd);
        }
    }
    if let Some(ch) = state.focused_child {
        if is_valid_hwnd(ch) && is_edit_class(&get_win_class(HWND(ch as *mut _))) {
            return Ok(HWND(ch as *mut _));
        }
    }
    let top =
        resolve_target_hwnd(state, None).ok_or_else(|| anyhow!("no window on sandbox desktop"))?;
    let top_hwnd = HWND(top as *mut _);
    if let Some(ed) = find_editable_child(top_hwnd) {
        return Ok(ed);
    }
    if let Some(ch) = state.focused_child {
        if is_valid_hwnd(ch) {
            return Ok(HWND(ch as *mut _));
        }
    }
    Ok(top_hwnd)
}

fn sandbox_worker(
    name: String,
    width: u32,
    height: u32,
    rx: Receiver<(Req, bool)>,
    init_tx: Sender<Result<Arc<Job>>>,
) {
    let orig_hdesk = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.unwrap_or_default();
    let name_w = wide_nul(&name);
    let hdesk = unsafe {
        CreateDesktopW(
            PCWSTR(name_w.as_ptr()),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            DESKTOP_ALL_ACCESS,
            None,
        )
    };
    let hdesk = match hdesk {
        Ok(h) if !h.is_invalid() => h,
        Ok(_) => {
            let _ = init_tx.send(Err(anyhow!("CreateDesktopW returned invalid handle")));
            return;
        }
        Err(e) => {
            let _ = init_tx.send(Err(anyhow!("CreateDesktopW('{name}') failed: {e}")));
            return;
        }
    };

    let job = match Job::create(&desktop_job_name(&name)) {
        Ok((job, _)) => Arc::new(job),
        Err(e) => {
            unsafe {
                let _ = CloseDesktop(hdesk);
            }
            let _ = init_tx.send(Err(anyhow!("job object for '{name}' failed: {e}")));
            return;
        }
    };

    if let Err(e) = unsafe { SetThreadDesktop(hdesk) } {
        unsafe {
            let _ = CloseDesktop(hdesk);
        }
        let _ = init_tx.send(Err(anyhow!("SetThreadDesktop('{name}') failed: {e}")));
        return;
    }

    let _ = init_tx.send(Ok(job.clone()));

    let mut state = WorkerState {
        name,
        hdesk,
        orig_hdesk,
        width,
        height,
        cursor_x: (width / 2) as i32,
        cursor_y: (height / 2) as i32,
        guide_ring: None,
        focused_hwnd: None,
        focused_child: None,
        launched_pids: Vec::new(),
        clipboard_local: String::new(),
        job,
    };

    let ks = KillSwitch::new();
    while let Ok((req, by_user)) = rx.recv() {
        // Checked here too: the stop may have come while the request waited its turn.
        let stop = (!by_user).then_some(&ks);
        let req = match stop.filter(|ks| ks.is_stopped()) {
            Some(ks) => match refuse_action(req, ks) {
                Some(other) => other,
                None => continue,
            },
            None => req,
        };
        match req {
            Req::Status(reply) => {
                let wins = enum_sandbox_windows(state.hdesk, state.focused_hwnd);
                let _ = reply.send(Ok(SandboxStatus {
                    active: true,
                    desktop_name: state.name.clone(),
                    width: state.width,
                    height: state.height,
                    cursor_x: state.cursor_x,
                    cursor_y: state.cursor_y,
                    focused_hwnd: state.focused_hwnd,
                    focused_child: state.focused_child,
                    launched_pids: state.launched_pids.clone(),
                    window_count: wins.len(),
                    process_count: state.job.pids().len(),
                    internal_clipboard_len: state.clipboard_local.chars().count(),
                }));
            }
            Req::ListWindows(reply) => {
                let _ = reply.send(Ok(enum_sandbox_windows(state.hdesk, state.focused_hwnd)));
            }
            Req::Launch {
                exe,
                args,
                cwd,
                wait_window_ms,
                reply,
            } => {
                let _ = reply.send(launch_process(
                    &mut state,
                    by_user,
                    &exe,
                    &args,
                    cwd.as_deref(),
                    wait_window_ms,
                ));
            }
            Req::Capture(reply) => {
                let _ = reply.send(capture_canvas(&state));
            }
            Req::MoveCursor { x, y, reply } => {
                state.cursor_x = x.clamp(0, state.width as i32 - 1);
                state.cursor_y = y.clamp(0, state.height as i32 - 1);
                let _ = reply.send(Ok((state.cursor_x, state.cursor_y)));
            }
            Req::GuideCircle {
                x,
                y,
                radius,
                reply,
            } => {
                state.guide_ring = Some((x, y, radius));
                state.cursor_x = x.clamp(0, state.width as i32 - 1);
                state.cursor_y = y.clamp(0, state.height as i32 - 1);
                let _ = reply.send(Ok(()));
            }
            Req::ClickXy {
                x,
                y,
                button,
                clicks,
                reply,
            } => {
                state.cursor_x = x.clamp(0, state.width as i32 - 1);
                state.cursor_y = y.clamp(0, state.height as i32 - 1);
                let wins = enum_sandbox_windows(state.hdesk, state.focused_hwnd);
                let hit = wins
                    .into_iter()
                    .find(|w| x >= w.left && x < w.right && y >= w.top && y < w.bottom);
                let Some(win) = hit else {
                    let _ = reply.send(Err(anyhow!("no window on sandbox desktop at ({x},{y})")));
                    continue;
                };
                let top = HWND(win.hwnd as *mut _);
                // The close button is outside the client area, where posted clicks do nothing.
                if button.trim().eq_ignore_ascii_case("left") && hits_close_button(top, x, y) {
                    unsafe {
                        let _ = PostMessageW(top, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    let _ = reply.send(Ok(win));
                    continue;
                }
                let target = find_child_at_point(top, x, y);
                state.focused_hwnd = Some(win.hwnd);
                state.focused_child = Some(target.0 as isize);

                let mut pt = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(target, &mut pt);
                    let lp =
                        LPARAM(((pt.y as u16 as usize) << 16 | (pt.x as u16 as usize)) as isize);
                    let (down, up, mk) = match button.trim().to_lowercase().as_str() {
                        "right" => (WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON),
                        "middle" => (WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON),
                        _ => (WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON),
                    };
                    let _ = PostMessageW(target, WM_MOUSEMOVE, WPARAM(0), lp);
                    for _ in 0..clicks.max(1) {
                        let _ = PostMessageW(target, down, WPARAM(mk), lp);
                        let _ = PostMessageW(target, up, WPARAM(0), lp);
                    }
                }
                let _ = reply.send(Ok(win));
            }
            Req::TypeText { text, hwnd, reply } => match resolve_text_target(&state, hwnd) {
                Ok(target) => {
                    let n = send_wm_char_text(target, &text, stop);
                    let total = text.chars().count();
                    let _ = reply.send(match stop.filter(|ks| ks.is_stopped()) {
                        Some(ks) => Err(anyhow!(
                            "typing cut off after {n} characters: {}",
                            ks.refusal()
                        )),
                        None if n < total => Err(anyhow!(
                            "typed only {n} of {total} characters; send the rest in another call"
                        )),
                        None => Ok((target.0 as isize, n)),
                    });
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
            Req::Hotkey { combo, hwnd, reply } => {
                let target = match resolve_text_target(&state, hwnd) {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        continue;
                    }
                };
                let norm = combo.trim().to_lowercase().replace(' ', "");
                let cls = get_win_class(target);
                if is_edit_class(&cls) {
                    match norm.as_str() {
                        "ctrl+a" => {
                            unsafe {
                                let _ = SendMessageW(target, EM_SETSEL, WPARAM(0), LPARAM(-1));
                            }
                            let _ = reply.send(Ok("sandbox_em_setsel_all".to_string()));
                            continue;
                        }
                        "ctrl+c" => {
                            let mut start: u32 = 0;
                            let mut end: u32 = 0;
                            unsafe {
                                let _ = SendMessageW(
                                    target,
                                    EM_GETSEL,
                                    WPARAM(&mut start as *mut _ as usize),
                                    LPARAM(&mut end as *mut _ as isize),
                                );
                            }
                            let full = read_window_text(target);
                            let units: Vec<u16> = full.encode_utf16().collect();
                            let s = (start as usize).min(units.len());
                            let e = (end as usize).min(units.len());
                            state.clipboard_local = if e > s {
                                String::from_utf16_lossy(&units[s..e])
                            } else {
                                String::new()
                            };
                            let _ = reply.send(Ok(format!(
                                "sandbox_internal_copy({} chars)",
                                state.clipboard_local.chars().count()
                            )));
                            continue;
                        }
                        "ctrl+x" => {
                            let mut start: u32 = 0;
                            let mut end: u32 = 0;
                            unsafe {
                                let _ = SendMessageW(
                                    target,
                                    EM_GETSEL,
                                    WPARAM(&mut start as *mut _ as usize),
                                    LPARAM(&mut end as *mut _ as isize),
                                );
                            }
                            let full = read_window_text(target);
                            let units: Vec<u16> = full.encode_utf16().collect();
                            let s = (start as usize).min(units.len());
                            let e = (end as usize).min(units.len());
                            state.clipboard_local = if e > s {
                                String::from_utf16_lossy(&units[s..e])
                            } else {
                                String::new()
                            };
                            send_edit_replace_sel(target, "");
                            let _ = reply.send(Ok(format!(
                                "sandbox_internal_cut({} chars)",
                                state.clipboard_local.chars().count()
                            )));
                            continue;
                        }
                        "ctrl+v" => {
                            let paste = state.clipboard_local.clone();
                            send_edit_replace_sel(target, &paste);
                            let _ = reply.send(Ok(format!(
                                "sandbox_internal_paste({} chars)",
                                paste.chars().count()
                            )));
                            continue;
                        }
                        _ => {}
                    }
                }

                let parts: Vec<&str> = combo
                    .split('+')
                    .map(|p| p.trim())
                    .filter(|p| !p.is_empty())
                    .collect();
                let mut vks = Vec::new();
                let mut parse_err = None;
                for p in parts {
                    match parse_vk(p) {
                        Ok((vk, _)) => vks.push(vk),
                        Err(e) => {
                            parse_err = Some(e);
                            break;
                        }
                    }
                }
                if let Some(e) = parse_err {
                    let _ = reply.send(Err(e));
                    continue;
                }
                // Posted keys carry no modifier state there: the page would get the bare letter.
                if cls.starts_with("Chrome_")
                    && vks.iter().any(|&v| v == VK_CONTROL || v == VK_MENU)
                {
                    let _ = reply.send(Err(anyhow!(
                        "Ctrl and Alt shortcuts do not reach browser windows on the hidden desktop"
                    )));
                    continue;
                }
                // A browser turns the key into its character itself; a second one would put a
                // stray tab into the next field.
                let with_char = !cls.starts_with("Chrome_");
                unsafe {
                    for &vk in &vks {
                        let _ = PostMessageW(target, WM_KEYDOWN, WPARAM(vk.0 as usize), LPARAM(0));
                        if !with_char {
                        } else if vk == VK_RETURN {
                            let _ = PostMessageW(target, WM_CHAR, WPARAM('\r' as usize), LPARAM(1));
                        } else if vk == VK_BACK {
                            let _ = PostMessageW(target, WM_CHAR, WPARAM(0x08), LPARAM(1));
                        } else if vk == VK_TAB {
                            let _ = PostMessageW(target, WM_CHAR, WPARAM('\t' as usize), LPARAM(1));
                        }
                    }
                    for &vk in vks.iter().rev() {
                        if vk == VK_CONTROL || vk == VK_SHIFT || vk == VK_MENU {
                            let _ = PostMessageW(
                                target,
                                WM_KEYUP,
                                WPARAM(vk.0 as usize),
                                LPARAM(0xC000_0001u32 as isize),
                            );
                        } else {
                            let _ = PostMessageW(
                                target,
                                WM_KEYUP,
                                WPARAM(vk.0 as usize),
                                LPARAM(0xC000_0001u32 as isize),
                            );
                        }
                    }
                }
                // Typed text is sent, not posted, and would overtake these keys.
                std::thread::sleep(HOTKEY_SETTLE);
                let _ = reply.send(Ok(format!("sandbox_post_hotkey({combo})")));
            }
            Req::Scroll {
                delta_lines,
                x,
                y,
                reply,
            } => {
                let sx = x.unwrap_or(state.cursor_x);
                let sy = y.unwrap_or(state.cursor_y);
                state.cursor_x = sx.clamp(0, state.width as i32 - 1);
                state.cursor_y = sy.clamp(0, state.height as i32 - 1);
                let Some(top) = resolve_target_hwnd(&state, None) else {
                    let _ = reply.send(Err(anyhow!("no window on sandbox desktop")));
                    continue;
                };
                let target = find_child_at_point(HWND(top as *mut _), sx, sy);
                let wheel = (delta_lines * 120) as i16 as u16;
                let wp = WPARAM((wheel as usize) << 16);
                let lp = LPARAM(((sy as u16 as usize) << 16 | (sx as u16 as usize)) as isize);
                unsafe {
                    let _ = PostMessageW(target, WM_MOUSEWHEEL, wp, lp);
                }
                let _ = reply.send(Ok(target.0 as isize));
            }
            Req::ReadText { hwnd, reply } => match resolve_text_target(&state, hwnd) {
                Ok(target) => {
                    let txt = read_window_text(target);
                    let _ = reply.send(Ok((target.0 as isize, txt)));
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
            Req::Elements {
                hwnd,
                max_items,
                reply,
            } => {
                let Some(top) = resolve_target_hwnd(&state, hwnd) else {
                    let _ = reply.send(Err(anyhow!("no window on sandbox desktop")));
                    continue;
                };
                // Prefer UIA first; if it fails or returns empty on hidden desktop, use Win32 child enumeration.
                match list_elements_for_hwnd(top, max_items) {
                    Ok(snap) if !snap.elements.is_empty() => {
                        let _ = reply.send(Ok((snap, "uia".to_string())));
                    }
                    _ => {
                        let elements = win32_list_elements(HWND(top as *mut _), max_items);
                        let snap = WindowSnapshot {
                            hwnd: top,
                            title: get_win_title(HWND(top as *mut _)),
                            elements,
                        };
                        let _ = reply.send(Ok((snap, "win32_children".to_string())));
                    }
                }
            }
            Req::PressElement {
                hwnd,
                id,
                name,
                reply,
            } => {
                let Some(top) = resolve_target_hwnd(&state, hwnd) else {
                    let _ = reply.send(Err(anyhow!("no window on sandbox desktop")));
                    continue;
                };
                let uia_res = if let Some(i) = id {
                    invoke_element_by_id(top, i, 120)
                } else if let Some(ref nm) = name {
                    invoke_element_by_name(top, nm, 120)
                } else {
                    let _ = reply.send(Err(anyhow!("provide id or name")));
                    continue;
                };
                if let Ok(el) = uia_res {
                    state.cursor_x = el.cx.clamp(0, state.width as i32 - 1);
                    state.cursor_y = el.cy.clamp(0, state.height as i32 - 1);
                    let _ = reply.send(Ok((el, "uia".to_string())));
                    continue;
                }
                // Fallback: Win32 child BM_CLICK / click message.
                let children = win32_find_child_hwnds(HWND(top as *mut _), 160);
                let found = if let Some(i) = id {
                    children.into_iter().find(|(el, _)| el.id == i)
                } else if let Some(ref nm) = name {
                    let ql = nm.trim().to_lowercase();
                    children
                        .iter()
                        .find(|(el, _)| el.name.to_lowercase() == ql)
                        .or_else(|| {
                            children
                                .iter()
                                .find(|(el, _)| el.name.to_lowercase().contains(&ql))
                        })
                        .cloned()
                } else {
                    None
                };
                match found {
                    Some((el, ch)) => {
                        state.cursor_x = el.cx.clamp(0, state.width as i32 - 1);
                        state.cursor_y = el.cy.clamp(0, state.height as i32 - 1);
                        unsafe {
                            if el.control_type == "button" {
                                let _ = PostMessageW(ch, BM_CLICK, WPARAM(0), LPARAM(0));
                            } else {
                                let _ =
                                    PostMessageW(ch, WM_LBUTTONDOWN, WPARAM(MK_LBUTTON), LPARAM(0));
                                let _ = PostMessageW(ch, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
                            }
                        }
                        let _ = reply.send(Ok((el, "win32_bm_click".to_string())));
                    }
                    None => {
                        let _ =
                            reply.send(Err(anyhow!("element not found via UIA or Win32 children")));
                    }
                }
            }
            Req::SetValue {
                hwnd,
                id,
                text,
                reply,
            } => {
                let Some(top) = resolve_target_hwnd(&state, hwnd) else {
                    let _ = reply.send(Err(anyhow!("no window on sandbox desktop")));
                    continue;
                };
                if let Ok(el) = set_element_value(top, id, &text, 120) {
                    let _ = reply.send(Ok((el, "uia".to_string())));
                    continue;
                }
                let children = win32_find_child_hwnds(HWND(top as *mut _), 160);
                if let Some((el, ch)) = children.into_iter().find(|(el, _)| el.id == id) {
                    let w = wide_nul(&text);
                    unsafe {
                        let _ =
                            SendMessageW(ch, WM_SETTEXT, WPARAM(0), LPARAM(w.as_ptr() as isize));
                    }
                    let _ = reply.send(Ok((el, "win32_wm_settext".to_string())));
                } else {
                    let _ = reply.send(Err(anyhow!("element #{id} not found")));
                }
            }
            Req::MoveWindow {
                hwnd,
                x,
                y,
                width,
                height,
                reply,
            } => {
                if !is_valid_hwnd(hwnd) {
                    let _ = reply.send(Err(anyhow!("invalid hwnd")));
                    continue;
                }
                let (w, h, flags) = match (width, height) {
                    (Some(rw), Some(rh)) => (rw, rh, SWP_NOACTIVATE | SWP_NOZORDER),
                    _ => (0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER),
                };
                let res =
                    unsafe { SetWindowPos(HWND(hwnd as *mut _), HWND_TOP, x, y, w, h, flags) };
                let _ = reply.send(res.map_err(|e| anyhow!("SetWindowPos failed: {e}")));
            }
            Req::CloseBrowsers(reply) => {
                close_browsers(&state);
                let _ = reply.send(Ok(()));
            }
            Req::Stop(reply) => {
                let _ = reply.send(Ok(shut_down_processes(&mut state)));
                break;
            }
        }
    }

    let _ = shut_down_processes(&mut state);
    std::thread::sleep(Duration::from_millis(120));
    unsafe {
        if !state.orig_hdesk.is_invalid() {
            let _ = SetThreadDesktop(state.orig_hdesk);
        }
        let _ = CloseDesktop(state.hdesk);
    }
}

fn hits_close_button(top: HWND, x: i32, y: i32) -> bool {
    let point = LPARAM((((y as u16 as u32) << 16) | x as u16 as u32) as isize);
    let mut hit = 0usize;
    unsafe {
        SendMessageTimeoutW(
            top,
            WM_NCHITTEST,
            WPARAM(0),
            point,
            SMTO_ABORTIFHUNG,
            500,
            Some(&mut hit),
        );
    }
    hit == HTCLOSE as usize
}

fn launch_process(
    state: &mut WorkerState,
    by_user: bool,
    exe: &str,
    args: &[String],
    cwd: Option<&str>,
    wait_window_ms: u64,
) -> Result<SandboxLaunchResult> {
    let profiles = crate::guard::agent_profile_root();
    let prepared = crate::guard::prepare(exe, args, cwd, &profiles, true, by_user)?;
    let cwd = prepared.cwd.as_deref().or(cwd);
    let desktop_path = format!("WinSta0\\{}", state.name);
    let mut cmd_w = wide_nul(&prepared.command_line);
    let mut desktop_w = wide_nul(&desktop_path);
    let cwd_w = cwd.map(wide_nul);

    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop_w.as_mut_ptr()),
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_SHOWNORMAL.0 as u16,
        ..Default::default()
    };
    let before_hwnds: std::collections::HashSet<isize> =
        enum_sandbox_windows(state.hdesk, state.focused_hwnd)
            .into_iter()
            .map(|w| w.hwnd)
            .collect();
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_w.as_mut_ptr()),
            None,
            None,
            false,
            // Suspended until it is in the job, so that no child can start outside of it.
            CREATE_SUSPENDED,
            None,
            cwd_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            &si,
            &mut pi,
        )
    }
    .map_err(|e| anyhow!("CreateProcessW('{exe}') on sandbox failed: {e}"))?;

    let assigned = state.job.assign(pi.hProcess);
    unsafe {
        if assigned.is_ok() {
            ResumeThread(pi.hThread);
        } else {
            let _ = TerminateProcess(pi.hProcess, 1);
        }
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
    }
    assigned?;

    let pid = pi.dwProcessId;
    if !state.launched_pids.contains(&pid) {
        state.launched_pids.push(pid);
    }

    let mut found_win = None;
    let deadline = Instant::now() + Duration::from_millis(wait_window_ms.min(10_000));
    while Instant::now() < deadline {
        let wins = enum_sandbox_windows(state.hdesk, state.focused_hwnd);
        // Match direct PID first, or a newly spawned child process window (e.g. calc.exe -> win32calc.exe).
        let picked = wins
            .iter()
            .find(|w| w.pid == pid)
            .or_else(|| wins.iter().find(|w| !before_hwnds.contains(&w.hwnd)))
            .cloned();
        if let Some(w) = picked {
            if !state.launched_pids.contains(&w.pid) {
                state.launched_pids.push(w.pid);
            }
            // Whatever lies outside the sandbox canvas cannot be captured or watched.
            let (canvas_w, canvas_h) = (state.width as i32, state.height as i32);
            if w.left < 0 || w.top < 0 || w.right > canvas_w || w.bottom > canvas_h {
                let width = w.width.min(canvas_w);
                let height = w.height.min(canvas_h);
                let _ = unsafe {
                    SetWindowPos(
                        HWND(w.hwnd as *mut _),
                        HWND_TOP,
                        w.left.clamp(0, canvas_w - width),
                        w.top.clamp(0, canvas_h - height),
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    )
                };
            }
            state.focused_hwnd = Some(w.hwnd);
            state.focused_child = find_editable_child(HWND(w.hwnd as *mut _)).map(|c| c.0 as isize);
            found_win = Some(w);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut notes = Vec::new();
    if prepared.agent_profile {
        notes.push("agent browser profile: it keeps the logins the user made there");
    }
    if found_win.is_none() && wait_window_ms > 0 {
        notes.push("no window appeared on the hidden desktop: the program may still be starting, have no window, or have handed off to a copy running elsewhere");
    }
    let note = (!notes.is_empty()).then(|| notes.join("; "));
    Ok(SandboxLaunchResult {
        pid: found_win.as_ref().map(|w| w.pid).unwrap_or(pid),
        desktop_path,
        hwnd: found_win.as_ref().map(|w| w.hwnd),
        title: found_win.map(|w| w.title),
        note,
    })
}

/// Ends the whole process tree, then the owners of windows still on the desktop. PIDs kept
/// from earlier launches are not used: Windows may have given them to another program since.
fn shut_down_processes(state: &mut WorkerState) -> Vec<u32> {
    let self_pid = std::process::id();
    let mut terminated = state.job.terminate();
    let mut owners: Vec<u32> = enum_sandbox_windows(state.hdesk, state.focused_hwnd)
        .into_iter()
        .map(|w| w.pid)
        .filter(|&pid| pid != 0 && pid != self_pid)
        .collect();
    owners.sort_unstable();
    owners.dedup();
    terminated.extend(terminate_pids(&owners));
    state.launched_pids.clear();
    terminated
}

/// A browser that is killed loses its latest cookies, so ask its windows to close first.
fn close_browsers(state: &WorkerState) {
    let mut pids = Vec::new();
    for w in enum_sandbox_windows(state.hdesk, state.focused_hwnd) {
        if w.class_name.starts_with("Chrome_WidgetWin") || w.class_name == "MozillaWindowClass" {
            let _ = unsafe { PostMessageW(HWND(w.hwnd as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            pids.push(w.pid);
        }
    }
    pids.sort_unstable();
    pids.dedup();
    let deadline = Instant::now() + BROWSER_CLOSE_TIMEOUT;
    for pid in pids {
        let left = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32;
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(h, left);
                let _ = CloseHandle(h);
            }
        }
    }
}

fn terminate_pids(pids: &[u32]) -> Vec<u32> {
    let mut done = Vec::new();
    for &pid in pids {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                if !h.is_invalid() {
                    if TerminateProcess(h, 0).is_ok() {
                        done.push(pid);
                    }
                    let _ = CloseHandle(h);
                }
            }
        }
    }
    done
}

#[cfg(test)]
mod name_tests {
    use super::check_desktop_name;

    #[test]
    fn only_panefly_desktops_may_be_used() {
        for name in ["Default", "default", "Winlogon", "Panefly\\x", "Panefly x"] {
            assert!(check_desktop_name(name).is_err(), "{name} must be refused");
        }
        assert!(check_desktop_name("PaneflyAgent").is_ok());
    }
}
