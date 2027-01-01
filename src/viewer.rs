//! Native Win32 viewer window for the isolated agent desktop (`panefly sandbox view`).
//!
//! Displays the live hidden-desktop canvas inside a regular resizable window on the user's screen
//! and forwards clicks, cursor movement, wheel scroll, Unicode/Cyrillic typing, and shortcuts
//! back into the sandbox without ever calling `SwitchDesktop`. The user's clipboard is read
//! only when they press Ctrl+V in this window. The Stop button is the emergency stop.
//!
//! Closing the window detaches cleanly (leaves a daemon-owned sandbox running; stops a local
//! standalone sandbox owned by the viewer itself).

use anyhow::{anyhow, Result};
use base64::Engine;
use image::{ImageBuffer, Rgb};
use serde_json::json;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, EndPaint, InvalidateRect, ScreenToClient, SelectObject, SetBkMode, SetTextColor,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, FW_MEDIUM, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_NODEREFERENCELINKS,
    OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11,
    VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_LEFT, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage,
    RegisterClassW, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage, CS_DBLCLKS,
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, IDC_ARROW, MSG, SW_SHOW, WM_CHAR,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_SIZE, WM_TIMER,
    WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowTextW, MoveWindow, PostMessageW, SendMessageW, SetWindowTextW, ES_AUTOHSCROLL,
    WINDOW_STYLE, WM_APP, WM_DROPFILES, WM_SETFONT, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CLIENTEDGE,
    WS_VISIBLE,
};

use crate::client::Client;
use crate::config::app_data_dir;
use crate::i18n::Lang;
use crate::safety::KillSwitch;
use crate::sandbox::Sandbox;

const TOOLBAR_H: i32 = 42;
const RUNBAR_H: i32 = 36;
/// Both rows above the picture of the hidden desktop.
const HEADER_H: i32 = TOOLBAR_H + RUNBAR_H;
const WM_APP_PICK_FILE: u32 = WM_APP + 1;
const EDIT_LEFT: i32 = 92;
const TIMER_REFRESH_ID: usize = 1;
const REFRESH_MS: u32 = 80; // ~12.5 fps
const CF_UNICODETEXT: u32 = 13;

#[derive(Debug, Clone)]
pub struct ViewerFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub window_count: usize,
    pub desktop_name: String,
    pub capture_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnId {
    LangToggle,
    Pause,
    Refresh,
    Snapshot,
    Stop,
    Run,
    OpenFile,
    Browser,
}

#[derive(Debug, Clone)]
pub struct ToolbarButton {
    pub id: BtnId,
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl ToolbarButton {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

pub trait ViewerBackend {
    fn source_label(&self) -> &str;
    fn fetch_frame(&mut self) -> Result<ViewerFrame>;
    fn click_xy(&mut self, x: i32, y: i32, button: &str, clicks: u32) -> Result<()>;
    fn move_cursor(&mut self, x: i32, y: i32) -> Result<()>;
    fn scroll(&mut self, delta_lines: i32, x: i32, y: i32) -> Result<()>;
    fn type_text(&mut self, text: &str) -> Result<()>;
    fn hotkey(&mut self, combo: &str) -> Result<()>;
    /// Starts a program on the desktop for the user; `false` when no window showed up.
    fn launch(&mut self, exe: &str, args: &[String]) -> Result<bool>;
}

pub struct LocalBackend {
    sandbox: Sandbox,
    /// A viewer on a hidden desktop is operated by agents, so its input counts as theirs.
    by_user: bool,
}

impl LocalBackend {
    pub fn new(sandbox: Sandbox) -> Self {
        Self {
            sandbox,
            by_user: crate::shell::on_users_desktop(),
        }
    }
}

impl ViewerBackend for LocalBackend {
    fn source_label(&self) -> &str {
        "local"
    }

    fn fetch_frame(&mut self) -> Result<ViewerFrame> {
        let frame = self.sandbox.capture()?;
        let status = self.sandbox.status()?;
        Ok(ViewerFrame {
            width: frame.width,
            height: frame.height,
            rgb: frame.rgb,
            cursor_x: status.cursor_x,
            cursor_y: status.cursor_y,
            window_count: status.window_count,
            desktop_name: status.desktop_name,
            capture_ms: frame.meta.capture_ms,
        })
    }

    fn click_xy(&mut self, x: i32, y: i32, button: &str, clicks: u32) -> Result<()> {
        let _ = self
            .sandbox
            .acting(self.by_user, |s| s.click_xy(x, y, button, clicks))?;
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> Result<()> {
        let _ = self.sandbox.move_cursor(x, y)?;
        Ok(())
    }

    fn scroll(&mut self, delta_lines: i32, x: i32, y: i32) -> Result<()> {
        let _ = self
            .sandbox
            .acting(self.by_user, |s| s.scroll(delta_lines, Some(x), Some(y)))?;
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<()> {
        let _ = self
            .sandbox
            .acting(self.by_user, |s| s.type_text(text, None))?;
        Ok(())
    }

    fn hotkey(&mut self, combo: &str) -> Result<()> {
        let _ = self
            .sandbox
            .acting(self.by_user, |s| s.hotkey(combo, None))?;
        Ok(())
    }

    fn launch(&mut self, exe: &str, args: &[String]) -> Result<bool> {
        let started = self.sandbox.acting(self.by_user, |s| {
            s.launch(exe.to_string(), args.to_vec(), home_dir(), 1500)
        })?;
        Ok(started.hwnd.is_some())
    }
}

pub struct DaemonBackend {
    client: Option<Client>,
    by_user: bool,
}

impl DaemonBackend {
    fn new(client: Client) -> Self {
        Self {
            client: Some(client),
            by_user: crate::shell::on_users_desktop(),
        }
    }

    /// Attaches to a running daemon that already has a desktop; starts nothing.
    fn attach_existing() -> Option<Self> {
        let mut backend = Self::new(Client::connect().ok()?);
        let status = backend.rpc(json!({"t": "sandbox_status"})).ok()?;
        let active = status.get("status")?.get("active")?.as_bool()?;
        active.then_some(backend)
    }

    fn rpc(&mut self, payload: serde_json::Value) -> Result<serde_json::Value> {
        if self.client.is_none() {
            self.client = Some(Client::connect()?);
        }
        let client = self.client.as_mut().ok_or_else(|| anyhow!("no daemon"))?;
        let val = match client.request(&payload) {
            Ok(v) => v,
            Err(e) => {
                self.client = None;
                return Err(e);
            }
        };
        if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let err = val
                .get("err")
                .and_then(|e| e.as_str())
                .unwrap_or("daemon error");
            return Err(anyhow!("{err}"));
        }
        Ok(val)
    }
}
impl ViewerBackend for DaemonBackend {
    fn source_label(&self) -> &str {
        "daemon"
    }

    fn fetch_frame(&mut self) -> Result<ViewerFrame> {
        let resp = self.rpc(json!({"t": "sandbox_capture_frame", "quality": 76}))?;
        let b64 = resp
            .get("jpeg_b64")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing jpeg_b64 in daemon response"))?;
        let jpeg = base64::engine::general_purpose::STANDARD.decode(b64)?;
        let img = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)?.to_rgb8();
        let width = img.width();
        let height = img.height();
        Ok(ViewerFrame {
            width,
            height,
            rgb: img.into_raw(),
            cursor_x: resp.get("cursor_x").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            cursor_y: resp.get("cursor_y").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            window_count: resp
                .get("window_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize,
            desktop_name: resp
                .get("desktop_name")
                .and_then(|v| v.as_str())
                .unwrap_or("PaneflyAgent")
                .to_string(),
            capture_ms: resp
                .get("capture_ms")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
        })
    }

    fn click_xy(&mut self, x: i32, y: i32, button: &str, clicks: u32) -> Result<()> {
        let _ = self.rpc(json!({
            "t": "sandbox_click_xy",
            "user": self.by_user,
            "x": x,
            "y": y,
            "button": button,
            "clicks": clicks
        }))?;
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> Result<()> {
        let _ = self.rpc(json!({
            "t": "sandbox_move_cursor",
            "x": x,
            "y": y
        }))?;
        Ok(())
    }

    fn scroll(&mut self, delta_lines: i32, x: i32, y: i32) -> Result<()> {
        let _ = self.rpc(json!({
            "t": "sandbox_scroll",
            "user": self.by_user,
            "delta_lines": delta_lines,
            "x": x,
            "y": y
        }))?;
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<()> {
        let _ = self.rpc(json!({
            "t": "sandbox_type_text",
            "user": self.by_user,
            "text": text
        }))?;
        Ok(())
    }

    fn hotkey(&mut self, combo: &str) -> Result<()> {
        let _ = self.rpc(json!({
            "t": "sandbox_hotkey",
            "user": self.by_user,
            "combo": combo
        }))?;
        Ok(())
    }

    fn launch(&mut self, exe: &str, args: &[String]) -> Result<bool> {
        let resp = self.rpc(json!({
            "t": "sandbox_launch",
            "user": self.by_user,
            "exe": exe,
            "args": args,
            "cwd": home_dir(),
            "wait_ms": 1500
        }))?;
        Ok(resp["launch"]["hwnd"].is_i64())
    }
}

pub fn compute_canvas_rect(client_w: i32, client_h: i32, src_w: u32, src_h: u32) -> CanvasRect {
    let area_w = client_w.max(1) as f64;
    let area_h = (client_h - HEADER_H).max(1) as f64;
    let sw = src_w.max(1) as f64;
    let sh = src_h.max(1) as f64;
    let scale = (area_w / sw).min(area_h / sh);
    let draw_w = (sw * scale).round().max(1.0) as i32;
    let draw_h = (sh * scale).round().max(1.0) as i32;
    let x = ((area_w - draw_w as f64) * 0.5).round() as i32;
    let y = HEADER_H + ((area_h - draw_h as f64) * 0.5).round() as i32;
    CanvasRect {
        x,
        y,
        w: draw_w,
        h: draw_h,
    }
}

pub fn client_to_sandbox(
    px: i32,
    py: i32,
    rect: CanvasRect,
    src_w: u32,
    src_h: u32,
) -> Option<(i32, i32)> {
    if rect.w <= 0 || rect.h <= 0 || src_w == 0 || src_h == 0 {
        return None;
    }
    if px < rect.x || px >= rect.x + rect.w || py < rect.y || py >= rect.y + rect.h {
        return None;
    }
    let rx = (px - rect.x) as f64 / rect.w as f64;
    let ry = (py - rect.y) as f64 / rect.h as f64;
    let sx = (rx * src_w as f64).floor() as i32;
    let sy = (ry * src_h as f64).floor() as i32;
    Some((sx.clamp(0, src_w as i32 - 1), sy.clamp(0, src_h as i32 - 1)))
}

fn home_dir() -> Option<String> {
    std::env::var("USERPROFILE").ok()
}

/// What the user typed into the address bar: a path, a link or a command line.
pub fn parse_target(input: &str) -> Option<(String, Vec<String>)> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let bare = text.trim_matches('"');
    if std::path::Path::new(bare).is_file() {
        return Some((bare.to_string(), Vec::new()));
    }
    let lower = text.to_ascii_lowercase();
    let host = lower.split('/').next().unwrap_or("");
    let site = !text.contains([' ', '\\', ':'])
        && host.rsplit_once('.').is_some_and(|(name, zone)| {
            !name.is_empty() && !["exe", "com.exe", "bat", "cmd", "lnk", "msc"].contains(&zone)
        });
    if site {
        return Some((format!("https://{text}"), Vec::new()));
    }
    // The program may be quoted; the rest follows the usual rules for arguments.
    let (program, rest) = match text.strip_prefix('"').and_then(|t| t.split_once('"')) {
        Some(parts) => parts,
        None => text.split_once(' ').unwrap_or((text, "")),
    };
    Some((program.to_string(), crate::shell::split_command_line(rest)))
}

/// The buttons of the second row, right of the address bar.
pub fn layout_run_buttons(client_w: i32, lang: Lang) -> Vec<ToolbarButton> {
    let mut right = client_w - 10;
    let h = 26;
    let y = TOOLBAR_H + (RUNBAR_H - h) / 2 - 2;
    [
        (BtnId::Browser, lang.browser(), 82),
        (BtnId::OpenFile, lang.pick_file(), 68),
        (BtnId::Run, lang.run_button(), 88),
    ]
    .into_iter()
    .map(|(id, label, w)| {
        let x = right - w;
        right = x - 6;
        ToolbarButton {
            id,
            label: label.to_string(),
            x,
            y,
            w,
            h,
        }
    })
    .collect()
}

fn pick_file(owner: HWND) -> Option<String> {
    let mut file = vec![0u16; 4096];
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        // Shortcuts are resolved by the launch itself, which keeps their arguments.
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_NODEREFERENCELINKS,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return None;
    }
    let end = file.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&file[..end]))
}

fn dropped_files(drop: HDROP) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        for i in 0..count {
            let mut buf = vec![0u16; 4096];
            let n = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            out.push(String::from_utf16_lossy(&buf[..n]));
        }
        DragFinish(drop);
    }
    out
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = vec![0u16; 4096];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn create_address_bar(parent: HWND, font: isize) -> Result<HWND> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            0,
            0,
            parent,
            None,
            hinst,
            None,
        )?;
        SendMessageW(edit, WM_SETFONT, WPARAM(font as usize), LPARAM(1));
        DragAcceptFiles(parent, true);
        place_address_bar(parent, edit);
        Ok(edit)
    }
}

fn place_address_bar(parent: HWND, edit: HWND) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(parent, &mut rc);
        // The label language does not move the buttons.
        let buttons = layout_run_buttons(rc.right - rc.left, Lang::En);
        let end = buttons.iter().map(|b| b.x).min().unwrap_or(rc.right) - 6;
        let _ = MoveWindow(
            edit,
            EDIT_LEFT,
            TOOLBAR_H + 3,
            (end - EDIT_LEFT).max(60),
            26,
            true,
        );
    }
}

pub fn layout_toolbar_buttons(
    client_w: i32,
    paused: bool,
    stopped: bool,
    lang: Lang,
) -> Vec<ToolbarButton> {
    let mut right = client_w - 10;
    let bh = 26;
    let by = (TOOLBAR_H - bh) / 2;
    let gap = 6;
    let defs: [(BtnId, &str, i32); 5] = [
        (BtnId::LangToggle, lang.code(), 38),
        (BtnId::Snapshot, lang.snapshot(), 82),
        (BtnId::Refresh, lang.refresh(), 88),
        (BtnId::Pause, lang.pause(paused), 74),
        (BtnId::Stop, lang.stop_agents(stopped), 104),
    ];
    let mut out = Vec::with_capacity(defs.len());
    for (id, label, w) in defs {
        let x = right - w;
        if x >= 180 {
            out.push(ToolbarButton {
                id,
                label: label.to_string(),
                x,
                y: by,
                w,
                h: bh,
            });
            right = x - gap;
        }
    }
    out
}

fn fill_rect_bgra(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    bgr: [u8; 3],
) {
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = (x0 + w).min(cw);
    let ey = (y0 + h).min(ch);
    for y in sy..ey {
        let row = (y * cw) as usize * 4;
        for x in sx..ex {
            let off = row + x as usize * 4;
            buf[off] = bgr[0];
            buf[off + 1] = bgr[1];
            buf[off + 2] = bgr[2];
            buf[off + 3] = 255;
        }
    }
}

fn draw_border_bgra(
    buf: &mut [u8],
    cw: i32,
    ch: i32,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    bgr: [u8; 3],
) {
    fill_rect_bgra(buf, cw, ch, x0, y0, w, 1, bgr);
    fill_rect_bgra(buf, cw, ch, x0, y0 + h - 1, w, 1, bgr);
    fill_rect_bgra(buf, cw, ch, x0, y0, 1, h, bgr);
    fill_rect_bgra(buf, cw, ch, x0 + w - 1, y0, 1, h, bgr);
}

fn blit_scaled_rgb_to_bgra(
    src_rgb: &[u8],
    sw: u32,
    sh: u32,
    dst_bgra: &mut [u8],
    cw: i32,
    ch: i32,
    rect: CanvasRect,
) {
    if sw == 0 || sh == 0 || rect.w <= 0 || rect.h <= 0 || src_rgb.len() < (sw * sh * 3) as usize {
        return;
    }
    let sw_i = sw as usize;
    let sh_i = sh as usize;
    let y0 = rect.y.max(0);
    let y1 = (rect.y + rect.h).min(ch);
    let x0 = rect.x.max(0);
    let x1 = (rect.x + rect.w).min(cw);

    // Exact 1:1 fast path
    if rect.w == sw as i32 && rect.h == sh as i32 {
        for dy in y0..y1 {
            let sy = (dy - rect.y) as usize;
            let src_row = sy * sw_i * 3;
            let dst_row = (dy * cw) as usize * 4;
            for dx in x0..x1 {
                let sx = (dx - rect.x) as usize;
                let si = src_row + sx * 3;
                let di = dst_row + dx as usize * 4;
                dst_bgra[di] = src_rgb[si + 2];
                dst_bgra[di + 1] = src_rgb[si + 1];
                dst_bgra[di + 2] = src_rgb[si];
                dst_bgra[di + 3] = 255;
            }
        }
        return;
    }

    // Crisp bilinear resampling so thin UI text stems (Ё, Т, ₽) stay readable when scaled.
    let sx_ratio = sw as f32 / rect.w as f32;
    let sy_ratio = sh as f32 / rect.h as f32;
    let max_x = (sw_i - 1) as f32;
    let max_y = (sh_i - 1) as f32;
    for dy in y0..y1 {
        let fy = (((dy - rect.y) as f32 + 0.5) * sy_ratio - 0.5).clamp(0.0, max_y);
        let y_a = fy.floor() as usize;
        let y_b = (y_a + 1).min(sh_i - 1);
        let wy = fy - y_a as f32;
        let iwy = 1.0 - wy;
        let row_a = y_a * sw_i * 3;
        let row_b = y_b * sw_i * 3;
        let dst_row = (dy * cw) as usize * 4;

        for dx in x0..x1 {
            let fx = (((dx - rect.x) as f32 + 0.5) * sx_ratio - 0.5).clamp(0.0, max_x);
            let x_a = fx.floor() as usize;
            let x_b = (x_a + 1).min(sw_i - 1);
            let wx = fx - x_a as f32;
            let iwx = 1.0 - wx;

            let i00 = row_a + x_a * 3;
            let i10 = row_a + x_b * 3;
            let i01 = row_b + x_a * 3;
            let i11 = row_b + x_b * 3;

            let w00 = iwx * iwy;
            let w10 = wx * iwy;
            let w01 = iwx * wy;
            let w11 = wx * wy;

            let r = src_rgb[i00] as f32 * w00
                + src_rgb[i10] as f32 * w10
                + src_rgb[i01] as f32 * w01
                + src_rgb[i11] as f32 * w11;
            let g = src_rgb[i00 + 1] as f32 * w00
                + src_rgb[i10 + 1] as f32 * w10
                + src_rgb[i01 + 1] as f32 * w01
                + src_rgb[i11 + 1] as f32 * w11;
            let b = src_rgb[i00 + 2] as f32 * w00
                + src_rgb[i10 + 2] as f32 * w10
                + src_rgb[i01 + 2] as f32 * w01
                + src_rgb[i11 + 2] as f32 * w11;

            let di = dst_row + dx as usize * 4;
            dst_bgra[di] = b.round().clamp(0.0, 255.0) as u8;
            dst_bgra[di + 1] = g.round().clamp(0.0, 255.0) as u8;
            dst_bgra[di + 2] = r.round().clamp(0.0, 255.0) as u8;
            dst_bgra[di + 3] = 255;
        }
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct ViewerState {
    backend: Box<dyn ViewerBackend>,
    lang: Lang,
    frame: Option<ViewerFrame>,
    canvas_rect: CanvasRect,
    buttons: Vec<ToolbarButton>,
    hover_btn: Option<BtnId>,
    paused: bool,
    fps_ema: f64,
    last_frame_at: Option<Instant>,
    last_move_sent: Instant,
    pending_high_surrogate: Option<u16>,
    flash_msg: Option<(String, Instant)>,
    last_error: Option<String>,
    ui_font: isize,
    ks: KillSwitch,
    /// The stop state the toolbar shows, which is what a click on its button answers to.
    shown_stopped: bool,
    /// The address bar.
    edit: HWND,
}

impl ViewerState {
    fn new(backend: Box<dyn ViewerBackend>, lang: Lang) -> Self {
        let ui_font = unsafe {
            let face = wide_nul("Segoe UI");
            CreateFontW(
                -13,
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                PCWSTR(face.as_ptr()),
            )
            .0 as isize
        };
        Self {
            backend,
            lang,
            frame: None,
            canvas_rect: CanvasRect {
                x: 0,
                y: HEADER_H,
                w: 1,
                h: 1,
            },
            buttons: Vec::new(),
            hover_btn: None,
            paused: false,
            fps_ema: 0.0,
            last_frame_at: None,
            last_move_sent: Instant::now() - Duration::from_secs(1),
            pending_high_surrogate: None,
            flash_msg: None,
            last_error: None,
            ui_font,
            ks: KillSwitch::new(),
            shown_stopped: false,
            edit: HWND::default(),
        }
    }

    fn status_line(&self) -> String {
        if let Some((ref msg, until)) = self.flash_msg {
            if Instant::now() < until {
                return msg.clone();
            }
        }
        if let Some(reason) = self.ks.reason() {
            return self.lang.agents_stopped(&reason);
        }
        if let Some(ref err) = self.last_error {
            return self.lang.error_prefix(self.backend.source_label(), err);
        }
        if let Some(ref f) = self.frame {
            format!(
                "Panefly · {} [{} · {}] · {}×{} · {} {} · {:.0} fps · {:.0} {} · ({},{})",
                f.desktop_name,
                self.backend.source_label(),
                self.lang.state_tag(self.paused),
                f.width,
                f.height,
                f.window_count,
                self.lang.win_short(),
                self.fps_ema,
                f.capture_ms,
                self.lang.ms_short(),
                f.cursor_x,
                f.cursor_y
            )
        } else {
            self.lang.waiting_frame(self.backend.source_label())
        }
    }

    fn refresh(&mut self) {
        let now = Instant::now();
        match self.backend.fetch_frame() {
            Ok(f) => {
                if let Some(prev) = self.last_frame_at {
                    let dt = now.duration_since(prev).as_secs_f64();
                    if dt > 0.001 {
                        let inst = 1.0 / dt;
                        self.fps_ema = if self.fps_ema == 0.0 {
                            inst
                        } else {
                            self.fps_ema * 0.75 + inst * 0.25
                        };
                    }
                }
                self.last_frame_at = Some(now);
                self.last_error = None;
                self.frame = Some(f);
            }
            Err(e) => {
                self.last_error = Some(e.to_string());
            }
        }
    }

    fn open(&mut self, exe: &str, args: &[String]) -> bool {
        let seconds = |n| Instant::now() + Duration::from_secs(n);
        let result = self.backend.launch(exe, args);
        let started = result.is_ok();
        let message = match result {
            Ok(true) => (self.lang.opening(exe), seconds(2)),
            Ok(false) => (self.lang.no_window().to_string(), seconds(6)),
            Err(e) => (self.lang.open_failed(&e.to_string()), seconds(10)),
        };
        self.flash_msg = Some(message);
        self.refresh();
        started
    }

    fn run_typed(&mut self) {
        if let Some((exe, args)) = parse_target(&window_text(self.edit)) {
            if self.open(&exe, &args) {
                unsafe {
                    let _ = SetWindowTextW(self.edit, None);
                }
            }
        }
    }

    fn save_snapshot(&mut self) {
        let Some(ref f) = self.frame else {
            self.flash_msg = Some((
                self.lang.no_frame().to_string(),
                Instant::now() + Duration::from_secs(2),
            ));
            return;
        };
        let dir = app_data_dir().join("shots");
        let _ = std::fs::create_dir_all(&dir);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = dir.join(format!("sandbox-{ts}.png"));
        match ImageBuffer::<Rgb<u8>, Vec<u8>>::from_raw(f.width, f.height, f.rgb.clone())
            .ok_or_else(|| anyhow!("invalid frame"))
            .and_then(|img| {
                img.save(&path)?;
                Ok(path.clone())
            }) {
            Ok(p) => {
                self.flash_msg = Some((
                    self.lang.saved_prefix(&p.display().to_string()),
                    Instant::now() + Duration::from_secs(3),
                ));
            }
            Err(e) => {
                self.flash_msg = Some((
                    self.lang.snapshot_err(&e.to_string()),
                    Instant::now() + Duration::from_secs(3),
                ));
            }
        }
    }

    /// Render the complete viewer frame (toolbar, buttons, text, letterboxed sandbox canvas)
    /// into a fresh top-down 32-bit BGRA DIB and blit it to `hdc_target`.
    /// Returns the raw BGRA bytes when `return_bgra` is true (used by headless smoke check).
    fn render(
        &mut self,
        hdc_target: windows::Win32::Graphics::Gdi::HDC,
        cw: i32,
        ch: i32,
        return_bgra: bool,
    ) -> Option<Vec<u8>> {
        let cw = cw.max(1);
        let ch = ch.max(1);
        let stopped = self.ks.is_stopped();
        self.shown_stopped = stopped;
        let mut buttons = layout_toolbar_buttons(cw, self.paused, stopped, self.lang);
        let text_right = buttons.iter().map(|b| b.x).min().unwrap_or(cw - 12) - 12;
        buttons.extend(layout_run_buttons(cw, self.lang));
        self.buttons = buttons.clone();
        let canvas_rect = if let Some(ref f) = self.frame {
            compute_canvas_rect(cw, ch, f.width, f.height)
        } else {
            CanvasRect {
                x: 0,
                y: HEADER_H,
                w: cw,
                h: (ch - HEADER_H).max(1),
            }
        };
        self.canvas_rect = canvas_rect;

        unsafe {
            let hdc_mem = CreateCompatibleDC(hdc_target);
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = cw;
            bi.bmiHeader.biHeight = -ch;
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB.0;
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(hdc_mem, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(hdc_mem);
                return None;
            };
            let old_bm = SelectObject(hdc_mem, hbm);

            if !bits.is_null() {
                let buf = std::slice::from_raw_parts_mut(bits as *mut u8, (cw * ch * 4) as usize);
                // Dark letterbox backdrop (#0D1117 in BGR)
                fill_rect_bgra(buf, cw, ch, 0, 0, cw, ch, [0x17, 0x11, 0x0D]);
                // Toolbar surface (#161B22 in BGR) + subtle bottom hairline (#30363D)
                fill_rect_bgra(buf, cw, ch, 0, 0, cw, HEADER_H, [0x22, 0x1B, 0x16]);
                fill_rect_bgra(buf, cw, ch, 0, HEADER_H - 1, cw, 1, [0x3D, 0x36, 0x30]);

                // Status dot (green when live, amber when paused, red on error)
                let dot_bgr = if self.last_error.is_some() || stopped {
                    [0x47, 0x47, 0xE5]
                } else if self.paused {
                    [0x33, 0xB3, 0xF5]
                } else {
                    [0x59, 0xC7, 0x3F]
                };
                fill_rect_bgra(buf, cw, ch, 12, (TOOLBAR_H - 8) / 2, 8, 8, dot_bgr);

                // Sandbox canvas
                if let Some(ref f) = self.frame {
                    blit_scaled_rgb_to_bgra(&f.rgb, f.width, f.height, buf, cw, ch, canvas_rect);
                    draw_border_bgra(
                        buf,
                        cw,
                        ch,
                        canvas_rect.x - 1,
                        canvas_rect.y - 1,
                        canvas_rect.w + 2,
                        canvas_rect.h + 2,
                        [0x3D, 0x36, 0x30],
                    );
                }

                // Toolbar buttons
                for b in &buttons {
                    let hovered = self.hover_btn == Some(b.id);
                    let active_pause = b.id == BtnId::Pause && self.paused;
                    let fill = if b.id == BtnId::Stop {
                        // Red while it can stop the agents, amber once they are stopped.
                        if stopped {
                            [0x1F, 0x70, 0x9A]
                        } else {
                            [0x2E, 0x2E, 0xA8]
                        }
                    } else if active_pause {
                        [0x80, 0x54, 0x1F]
                    } else if hovered {
                        [0x40, 0x36, 0x2E]
                    } else {
                        [0x2E, 0x26, 0x21]
                    };
                    let border = if hovered || active_pause {
                        [0xFF, 0xA0, 0x2E]
                    } else {
                        [0x4A, 0x40, 0x38]
                    };
                    fill_rect_bgra(buf, cw, ch, b.x, b.y, b.w, b.h, fill);
                    draw_border_bgra(buf, cw, ch, b.x, b.y, b.w, b.h, border);
                }
            }

            // Crisp GDI text pass
            let old_font = if self.ui_font != 0 {
                SelectObject(
                    hdc_mem,
                    windows::Win32::Graphics::Gdi::HGDIOBJ(self.ui_font as *mut c_void),
                )
            } else {
                Default::default()
            };
            SetBkMode(hdc_mem, TRANSPARENT);
            SetTextColor(hdc_mem, COLORREF(0x00F0EAE6)); // soft off-white

            let mut label_u16: Vec<u16> = self.lang.run_label().encode_utf16().collect();
            let mut label_rc = RECT {
                left: 12,
                top: TOOLBAR_H,
                right: EDIT_LEFT - 4,
                bottom: HEADER_H - 4,
            };
            DrawTextW(
                hdc_mem,
                &mut label_u16,
                &mut label_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            let mut status_rc = RECT {
                left: 28,
                top: 0,
                right: text_right.max(40),
                bottom: TOOLBAR_H,
            };
            let mut status_u16: Vec<u16> = self.status_line().encode_utf16().collect();
            DrawTextW(
                hdc_mem,
                &mut status_u16,
                &mut status_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            for b in &buttons {
                let mut brc = RECT {
                    left: b.x,
                    top: b.y,
                    right: b.x + b.w,
                    bottom: b.y + b.h,
                };
                let mut label_u16: Vec<u16> = b.label.encode_utf16().collect();
                DrawTextW(
                    hdc_mem,
                    &mut label_u16,
                    &mut brc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }

            if self.ui_font != 0 {
                SelectObject(hdc_mem, old_font);
            }

            let out_bgra = if return_bgra && !bits.is_null() {
                Some(std::slice::from_raw_parts(bits as *const u8, (cw * ch * 4) as usize).to_vec())
            } else {
                None
            };

            let _ = BitBlt(hdc_target, 0, 0, cw, ch, hdc_mem, 0, 0, SRCCOPY);
            SelectObject(hdc_mem, old_bm);
            let _ = DeleteObject(hbm);
            let _ = DeleteDC(hdc_mem);
            out_bgra
        }
    }
}

impl Drop for ViewerState {
    fn drop(&mut self) {
        if self.ui_font != 0 {
            unsafe {
                let _ = DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(
                    self.ui_font as *mut c_void,
                ));
            }
        }
    }
}

fn low_i16(lp: LPARAM) -> i32 {
    (lp.0 as u32 & 0xFFFF) as i16 as i32
}

fn high_i16(lp: LPARAM) -> i32 {
    ((lp.0 as u32 >> 16) & 0xFFFF) as i16 as i32
}

fn map_vk_to_hotkey(vk: u16, ctrl: bool) -> Option<&'static str> {
    if ctrl {
        if vk > 0xFF {
            return None;
        }
        return match vk as u8 {
            b'A' => Some("ctrl+a"),
            b'C' => Some("ctrl+c"),
            b'X' => Some("ctrl+x"),
            b'V' => Some("ctrl+v"),
            b'Z' => Some("ctrl+z"),
            b'Y' => Some("ctrl+y"),
            b'S' => Some("ctrl+s"),
            _ => None,
        };
    }
    match vk {
        x if x == VK_RETURN.0 => Some("enter"),
        x if x == VK_BACK.0 => Some("backspace"),
        x if x == VK_TAB.0 => Some("tab"),
        x if x == VK_DELETE.0 => Some("delete"),
        x if x == VK_ESCAPE.0 => Some("esc"),
        x if x == VK_HOME.0 => Some("home"),
        x if x == VK_END.0 => Some("end"),
        x if x == VK_PRIOR.0 => Some("pgup"),
        x if x == VK_NEXT.0 => Some("pgdn"),
        x if x == VK_LEFT.0 => Some("left"),
        x if x == VK_RIGHT.0 => Some("right"),
        x if x == VK_UP.0 => Some("up"),
        x if x == VK_DOWN.0 => Some("down"),
        x if x == VK_F1.0 => Some("f1"),
        x if x == VK_F2.0 => Some("f2"),
        x if x == VK_F3.0 => Some("f3"),
        x if x == VK_F4.0 => Some("f4"),
        x if x == VK_F5.0 => Some("f5"),
        x if x == VK_F6.0 => Some("f6"),
        x if x == VK_F7.0 => Some("f7"),
        x if x == VK_F8.0 => Some("f8"),
        x if x == VK_F9.0 => Some("f9"),
        x if x == VK_F10.0 => Some("f10"),
        x if x == VK_F11.0 => Some("f11"),
        x if x == VK_F12.0 => Some("f12"),
        _ => None,
    }
}

fn clipboard_text(owner: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(owner).ok()?;
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|handle| {
            let memory = HGLOBAL(handle.0);
            let ptr = GlobalLock(memory) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(ptr, GlobalSize(memory) / 2);
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let text = String::from_utf16_lossy(&units[..end]).replace("\r\n", "\n");
            let _ = GlobalUnlock(memory);
            Some(text)
        });
        let _ = CloseClipboard();
        text.filter(|t| !t.is_empty())
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewerState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            place_address_bar(hwnd, state.edit);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_REFRESH_ID {
                if !state.paused {
                    state.refresh();
                    let _ = InvalidateRect(hwnd, None, false);
                } else if state.ks.is_stopped() != state.shown_stopped {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = state.render(hdc, rc.right - rc.left, rc.bottom - rc.top, false);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let px = low_i16(lparam);
            let py = high_i16(lparam);
            let new_hover = state
                .buttons
                .iter()
                .find(|b| b.contains(px, py))
                .map(|b| b.id);
            if new_hover != state.hover_btn {
                state.hover_btn = new_hover;
                let _ = InvalidateRect(hwnd, None, false);
            }
            if !state.paused && state.last_move_sent.elapsed() >= Duration::from_millis(35) {
                if let Some(ref f) = state.frame {
                    if let Some((sx, sy)) =
                        client_to_sandbox(px, py, state.canvas_rect, f.width, f.height)
                    {
                        state.last_move_sent = Instant::now();
                        let _ = state.backend.move_cursor(sx, sy);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let px = low_i16(lparam);
            let py = high_i16(lparam);
            if msg == WM_LBUTTONDOWN {
                if let Some(btn) = state.buttons.iter().find(|b| b.contains(px, py)).cloned() {
                    match btn.id {
                        BtnId::LangToggle => {
                            state.lang = state.lang.toggle();
                            let t =
                                wide_nul(&state.lang.viewer_title(state.backend.source_label()));
                            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                                hwnd,
                                PCWSTR(t.as_ptr()),
                            );
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        BtnId::Pause => {
                            state.paused = !state.paused;
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        BtnId::Refresh => {
                            state.refresh();
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        BtnId::Snapshot => {
                            state.save_snapshot();
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        BtnId::Run => {
                            state.run_typed();
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        BtnId::Browser => {
                            state.open("chrome", &[]);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        // The dialog runs its own message loop, so it opens outside this one.
                        BtnId::OpenFile => {
                            let _ = PostMessageW(hwnd, WM_APP_PICK_FILE, WPARAM(0), LPARAM(0));
                        }
                        BtnId::Stop => {
                            // Never resumes unless the button offered it.
                            if state.shown_stopped {
                                if crate::shell::on_users_desktop() {
                                    state.ks.resume();
                                }
                            } else {
                                state.ks.trigger("viewer button");
                            }
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                    return LRESULT(0);
                }
            }
            // Typing now goes to the hidden desktop, not to the address bar.
            let _ = SetFocus(hwnd);
            let (btn_name, clicks) = match msg {
                WM_LBUTTONDBLCLK => ("left", 2),
                WM_RBUTTONDOWN => ("right", 1),
                WM_MBUTTONDOWN => ("middle", 1),
                _ => ("left", 1),
            };
            if let Some(ref f) = state.frame {
                if let Some((sx, sy)) =
                    client_to_sandbox(px, py, state.canvas_rect, f.width, f.height)
                {
                    if let Err(e) = state.backend.click_xy(sx, sy, btn_name, clicks) {
                        state.last_error = Some(e.to_string());
                    } else {
                        state.refresh();
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let mut pt = POINT {
                x: low_i16(lparam),
                y: high_i16(lparam),
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let delta = ((wparam.0 >> 16) as u16 as i16) as i32;
            let lines = ((delta as f64 / 120.0) * 3.0).round() as i32;
            if lines != 0 {
                if let Some(ref f) = state.frame {
                    let (sx, sy) =
                        client_to_sandbox(pt.x, pt.y, state.canvas_rect, f.width, f.height)
                            .unwrap_or((f.cursor_x, f.cursor_y));
                    let _ = state.backend.scroll(lines, sx, sy);
                    state.refresh();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            let code = wparam.0 as u16;
            if (0xD800..=0xDBFF).contains(&code) {
                state.pending_high_surrogate = Some(code);
                return LRESULT(0);
            }
            let text_opt = if (0xDC00..=0xDFFF).contains(&code) {
                state
                    .pending_high_surrogate
                    .take()
                    .and_then(|hi| String::from_utf16(&[hi, code]).ok())
            } else {
                state.pending_high_surrogate = None;
                if code >= 0x20 && code != 0x7F {
                    char::from_u32(code as u32).map(|c| c.to_string())
                } else {
                    None
                }
            };
            if let Some(s) = text_opt {
                if let Err(e) = state.backend.type_text(&s) {
                    state.last_error = Some(e.to_string());
                } else {
                    state.refresh();
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if let Some(combo) = map_vk_to_hotkey(wparam.0 as u16, ctrl) {
                // Paste means the user's clipboard here, which the hidden desktop cannot reach
                // by key messages.
                let sent = if combo == "ctrl+v" {
                    clipboard_text(hwnd)
                        .filter(|_| crate::shell::on_users_desktop())
                        .map_or(Ok(()), |text| state.backend.type_text(&text))
                } else {
                    state.backend.hotkey(combo)
                };
                if let Err(e) = sent {
                    state.last_error = Some(e.to_string());
                } else {
                    state.refresh();
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            for file in dropped_files(HDROP(wparam.0 as *mut c_void)) {
                state.open(&file, &[]);
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = KillTimer(hwnd, TIMER_REFRESH_ID);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn create_viewer_window(title: &str, client_w: i32, client_h: i32) -> Result<HWND> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class_name = wide_nul("PaneflySandboxViewer");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let mut wr = RECT {
            left: 0,
            top: 0,
            right: client_w,
            bottom: client_h,
        };
        let _ = AdjustWindowRect(&mut wr, WS_OVERLAPPEDWINDOW, false);
        let title_w = wide_nul(title);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            wr.right - wr.left,
            wr.bottom - wr.top,
            None,
            None,
            hinst,
            None,
        )?;
        if hwnd.is_invalid() {
            return Err(anyhow!("CreateWindowExW for sandbox viewer failed"));
        }
        Ok(hwnd)
    }
}

pub fn run_viewer(
    standalone: bool,
    desktop_name: &str,
    width: u32,
    height: u32,
    launch_exe: Option<&str>,
    lang: Lang,
) -> Result<()> {
    if !standalone && launch_exe.is_none() && crate::tray::focus_viewer() {
        return Ok(());
    }
    // Two quick clicks must not open two viewers.
    if !standalone
        && crate::shell::on_users_desktop()
        && !crate::shell::claim("Local\\panefly-viewer")
    {
        return hand_over(launch_exe);
    }
    let backend: Box<dyn ViewerBackend> = if standalone {
        let sb = Sandbox::start(desktop_name, width, height)?;
        if let Some(exe) = launch_exe {
            if let Err(e) = sb.launch(exe.to_string(), vec![], None, 3000) {
                eprintln!("launch failed: {e}");
            }
        }
        Box::new(LocalBackend::new(sb))
    } else {
        // The desktop the MCP server and the CLI work on.
        let mut daemon = DaemonBackend::new(Client::connect_or_spawn()?);
        daemon.rpc(json!({
            "t": "sandbox_start",
            "name": desktop_name,
            "width": width,
            "height": height
        }))?;
        if let Some(exe) = launch_exe {
            let cwd = std::env::current_dir().ok();
            if let Err(e) = daemon.rpc(json!({
                "t": "sandbox_launch",
                "exe": exe,
                "cwd": cwd,
                "wait_ms": 3000
            })) {
                eprintln!("launch failed: {e}");
            }
        }
        Box::new(daemon)
    };
    let init_w = width.min(1120) as i32;
    let init_h = (((init_w as f64) * (height as f64 / width.max(1) as f64)).round() as i32
        + HEADER_H)
        .min(780);
    let title = lang.viewer_title(backend.source_label());
    let hwnd = create_viewer_window(&title, init_w, init_h)?;

    let mut state = Box::new(ViewerState::new(backend, lang));
    state.ks.start_hotkey_listener();
    state.edit = create_address_bar(hwnd, state.ui_font)?;
    state.refresh();
    let state_ptr = &mut *state as *mut ViewerState;

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetTimer(hwnd, TIMER_REFRESH_ID, REFRESH_MS, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_APP_PICK_FILE {
                if let Some(file) = pick_file(hwnd) {
                    (*state_ptr).open(&file, &[]);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                continue;
            }
            let edit = (*state_ptr).edit;
            if msg.hwnd == edit && msg.message == WM_KEYDOWN && msg.wParam.0 == VK_RETURN.0 as usize
            {
                (*state_ptr).run_typed();
                let _ = InvalidateRect(hwnd, None, false);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }

    drop(state);
    Ok(())
}

/// Another viewer is open or opening: passes it what was asked for and brings it to the front.
fn hand_over(launch_exe: Option<&str>) -> Result<()> {
    if let Some(exe) = launch_exe {
        let mut daemon = DaemonBackend::new(Client::connect_or_spawn()?);
        daemon.rpc(json!({
            "t": "sandbox_launch",
            "exe": exe,
            "cwd": std::env::current_dir().ok(),
            "wait_ms": 3000
        }))?;
    }
    for _ in 0..100 {
        if crate::tray::focus_viewer() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(anyhow!("another viewer is starting but shows no window"))
}

fn smoke_desktop(lang: Lang) -> Result<Sandbox> {
    let sb = Sandbox::start("PaneflyDesktop", 1280, 800)?;
    let np = sb.launch(
        "C:\\Windows\\system32\\notepad.exe".to_string(),
        vec![],
        None,
        3000,
    )?;
    if let Some(h) = np.hwnd {
        let _ = sb.set_window_bounds(h, 48, 48, 760, 480);
        std::thread::sleep(Duration::from_millis(180));
        let sample = match lang {
            Lang::En => "Hidden desktop live! Cyrillic OK: Ёжик «Тест» — 100 ₽",
            Lang::Ru => "Окно просмотра работает! Ёжик «Тест» — 100 ₽",
        };
        let _ = sb.type_text(sample, Some(h));
        let _ = sb.guide_circle(420, 260, 46);
    }
    Ok(sb)
}

/// Headless smoke verification: creates the viewer window WITHOUT calling `ShowWindow`,
/// renders the exact composite viewer surface (toolbar + text + buttons + letterboxed canvas)
/// to a PNG file and checks coordinate mapping. It shows the shared desktop when the daemon
/// has one; otherwise it starts a private one with Notepad and a guide ring.
pub fn smoke_test_viewer(out_path: &str, lang: Lang) -> Result<serde_json::Value> {
    let backend: Box<dyn ViewerBackend> = match DaemonBackend::attach_existing() {
        Some(daemon) => Box::new(daemon),
        None => Box::new(LocalBackend::new(smoke_desktop(lang)?)),
    };
    let source = backend.source_label().to_string();
    let cw = 1024i32;
    let ch = 682i32;
    let hwnd = create_viewer_window("Panefly Smoke", cw, ch)?;
    let mut state = ViewerState::new(backend, lang);
    state.refresh();
    std::thread::sleep(Duration::from_millis(65));
    state.refresh();
    state.hover_btn = Some(BtnId::Pause);

    let bgra = unsafe {
        let hdc = windows::Win32::Graphics::Gdi::GetDC(hwnd);
        let res = state.render(hdc, cw, ch, true);
        windows::Win32::Graphics::Gdi::ReleaseDC(hwnd, hdc);
        let _ = DestroyWindow(hwnd);
        res.ok_or_else(|| anyhow!("failed to render viewer DIB"))?
    };

    let mut rgb = vec![0u8; (cw * ch * 3) as usize];
    for i in 0..(cw * ch) as usize {
        rgb[i * 3] = bgra[i * 4 + 2];
        rgb[i * 3 + 1] = bgra[i * 4 + 1];
        rgb[i * 3 + 2] = bgra[i * 4];
    }
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
        ImageBuffer::from_raw(cw as u32, ch as u32, rgb).ok_or_else(|| anyhow!("bad image"))?;
    let path = PathBuf::from(out_path);
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    img.save(&path)?;

    let mapped_center = client_to_sandbox(
        state.canvas_rect.x + state.canvas_rect.w / 2,
        state.canvas_rect.y + state.canvas_rect.h / 2,
        state.canvas_rect,
        1280,
        800,
    );
    let mapped_toolbar = client_to_sandbox(100, 12, state.canvas_rect, 1280, 800);
    let rect = state.canvas_rect;
    let frame_ok = state.frame.is_some();
    drop(state);

    Ok(json!({
        "ok": true,
        "shown_on_screen": false,
        "source": source,
        "out": out_path,
        "viewer_size": [cw, ch],
        "canvas_rect": [rect.x, rect.y, rect.w, rect.h],
        "frame_captured": frame_ok,
        "mapped_center": mapped_center,
        "mapped_toolbar": mapped_toolbar,
        "expected_toolbar": null
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_canvas_letterbox_and_mapping() {
        let r = compute_canvas_rect(1024, 718, 1280, 800);
        // 718 - 78 = 640 => exact 16:10 fit (1024x640) below the header
        assert_eq!(r.x, 0);
        assert_eq!(r.y, HEADER_H);
        assert_eq!(r.w, 1024);
        assert_eq!(r.h, 640);
        assert_eq!(client_to_sandbox(0, HEADER_H, r, 1280, 800), Some((0, 0)));
        assert_eq!(
            client_to_sandbox(512, HEADER_H + 320, r, 1280, 800),
            Some((640, 400))
        );
        assert_eq!(client_to_sandbox(512, 10, r, 1280, 800), None);
    }

    #[test]
    fn test_toolbar_buttons_layout() {
        let ru = layout_toolbar_buttons(1024, false, false, Lang::Ru);
        assert_eq!(ru.len(), 5);
        assert!(ru.iter().all(|b| b.x >= 0 && b.x + b.w <= 1024));
        assert_eq!(ru[0].label, "RU");
        assert_eq!(ru[3].label, "Пауза");
        let ru_paused = layout_toolbar_buttons(1024, true, false, Lang::Ru);
        assert_eq!(ru_paused[3].label, "Пуск");

        let en = layout_toolbar_buttons(1024, false, false, Lang::En);
        assert_eq!(en[0].label, "EN");
        assert_eq!(en[1].label, "Snapshot");
        assert_eq!(en[2].label, "Refresh");
        assert_eq!(en[3].label, "Pause");
        assert_eq!(
            layout_toolbar_buttons(1024, true, true, Lang::En)[3].label,
            "Resume"
        );
    }

    #[test]
    fn address_bar_input() {
        let parsed = |s| parse_target(s).unwrap();
        assert_eq!(parsed("example.com/a").0, "https://example.com/a");
        assert_eq!(parsed("notepad.exe").0, "notepad.exe");
        let (exe, args) = parsed(r#""C:\a b\x.exe" -v "c d""#);
        assert_eq!(exe, r"C:\a b\x.exe");
        assert_eq!(args, ["-v", "c d"]);
        assert_eq!(
            parsed("pwsh -NoLogo"),
            ("pwsh".into(), vec!["-NoLogo".into()])
        );
        assert!(parse_target("  ").is_none());
    }

    #[test]
    fn test_vk_mapping() {
        assert_eq!(map_vk_to_hotkey(b'C' as u16, true), Some("ctrl+c"));
        assert_eq!(map_vk_to_hotkey(b'V' as u16, true), Some("ctrl+v"));
        assert_eq!(map_vk_to_hotkey(VK_BACK.0, false), Some("backspace"));
        assert_eq!(map_vk_to_hotkey(VK_RETURN.0, false), Some("enter"));
        assert_eq!(map_vk_to_hotkey(b'A' as u16, false), None);
    }
}
