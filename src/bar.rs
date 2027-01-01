//! Native Win32 floating chat bar UI (`panefly ui`).
//!
//! Compact always-on-top dark strip with:
//! - Draggable header (status dot, mode toggle `Sandbox`/`Screen`, `View`, `EN`/`RU`, `×`)
//! - Native Win32 text input (`EDIT`, full Cyrillic/Unicode + clipboard + Enter to run)
//! - `Run`/`Stop` and `Say` (Windows SAPI5 TTS) buttons
//! - Status / streaming reply line + emergency stop (Ctrl+Alt+Pause)
//!
//! Zero Python, zero Electron, zero autostart.

use anyhow::{anyhow, Result};
use image::{ImageBuffer, Rgb};
use serde_json::json;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, InvalidateRect, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FW_MEDIUM, FW_SEMIBOLD, HGDIOBJ,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    ES_AUTOHSCROLL, GWLP_USERDATA, GWLP_WNDPROC, HTCAPTION, IDC_ARROW, MSG, SM_CXSCREEN,
    SM_CYSCREEN, SW_SHOW, WM_APP, WM_CHAR, WM_CLOSE, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCLBUTTONDOWN, WM_PAINT, WM_SETFONT, WNDCLASSW,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};

use crate::brain::http_stream::HttpStreamBrain;
use crate::brain::ActionCmd;
use crate::capture::capture_once;
use crate::config::Config;
use crate::i18n::Lang;
use crate::router::{parse_local_command, LocalAction};
use crate::safety::{redact_secrets, KillSwitch};
use crate::uia::{format_elements_compact, list_foreground_elements};
use crate::voice;

pub const BAR_W: i32 = 660;
pub const BAR_H: i32 = 108;
const HEADER_H: i32 = 30;
const EDIT_ID: i32 = 101;
const WM_BAR_UPDATE: u32 = WM_APP + 42;
const WM_BAR_SUBMIT: u32 = WM_APP + 43;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarBtnId {
    ModeToggle,
    View,
    LangToggle,
    Close,
    Run,
    Speak,
}

#[derive(Debug, Clone)]
pub struct BarButton {
    pub id: BarBtnId,
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl BarButton {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarMode {
    Sandbox,
    Screen,
}

pub fn edit_rect(bar_w: i32) -> (i32, i32, i32, i32) {
    let x = 14;
    let y = HEADER_H + 10;
    let w = (bar_w - 14 - 14 - 72 - 6 - 58 - 8).max(160);
    let h = 30;
    (x, y, w, h)
}

pub fn layout_bar_buttons(bar_w: i32, lang: Lang, mode: BarMode, busy: bool) -> Vec<BarButton> {
    let mut out = Vec::with_capacity(6);
    // Header right buttons
    let hh = 22;
    let hy = (HEADER_H - hh) / 2;
    let mut right = bar_w - 8;
    let header_defs: [(BarBtnId, &str, i32); 4] = [
        (BarBtnId::Close, "×", 24),
        (BarBtnId::LangToggle, lang.code(), 34),
        (BarBtnId::View, lang.view(), 54),
        (
            BarBtnId::ModeToggle,
            match mode {
                BarMode::Sandbox => lang.mode_sandbox(),
                BarMode::Screen => lang.mode_screen(),
            },
            78,
        ),
    ];
    for (id, label, w) in header_defs {
        let x = right - w;
        out.push(BarButton {
            id,
            label: label.to_string(),
            x,
            y: hy,
            w,
            h: hh,
        });
        right = x - 6;
    }

    // Main row buttons (right of input box)
    let (ex, ey, ew, eh) = edit_rect(bar_w);
    let run_x = ex + ew + 8;
    out.push(BarButton {
        id: BarBtnId::Run,
        label: lang.run(busy).to_string(),
        x: run_x,
        y: ey,
        w: 72,
        h: eh,
    });
    out.push(BarButton {
        id: BarBtnId::Speak,
        label: lang.speak().to_string(),
        x: run_x + 72 + 6,
        y: ey,
        w: 58,
        h: eh,
    });
    out
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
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

#[derive(Default)]
struct SharedStatus {
    busy: bool,
    status_text: String,
    last_reply: String,
    is_error: bool,
}

struct BarState {
    lang: Lang,
    mode: BarMode,
    hover_btn: Option<BarBtnId>,
    buttons: Vec<BarButton>,
    edit_hwnd: HWND,
    orig_edit_proc: isize,
    shared: Arc<Mutex<SharedStatus>>,
    ks: KillSwitch,
    ui_font: isize,
    bold_font: isize,
    edit_brush: isize,
}

impl BarState {
    fn new(lang: Lang, ks: KillSwitch) -> Self {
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
        let bold_font = unsafe {
            let face = wide_nul("Segoe UI");
            CreateFontW(
                -13,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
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
        // #0D1117 in COLORREF (0x00BBGGRR)
        let edit_brush = unsafe { CreateSolidBrush(COLORREF(0x0017110D)).0 as isize };
        let shared = Arc::new(Mutex::new(SharedStatus {
            busy: false,
            status_text: lang.bar_idle_hint().to_string(),
            last_reply: String::new(),
            is_error: false,
        }));
        Self {
            lang,
            mode: BarMode::Sandbox,
            hover_btn: None,
            buttons: Vec::new(),
            edit_hwnd: HWND(std::ptr::null_mut()),
            orig_edit_proc: 0,
            shared,
            ks,
            ui_font,
            bold_font,
            edit_brush,
        }
    }

    fn read_input_text(&self) -> String {
        if self.edit_hwnd.0.is_null() {
            return String::new();
        }
        unsafe {
            let len = GetWindowTextLengthW(self.edit_hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = GetWindowTextW(self.edit_hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got as usize])
                .trim()
                .to_string()
        }
    }

    fn clear_input(&self) {
        if !self.edit_hwnd.0.is_null() {
            unsafe {
                let empty = wide_nul("");
                let _ = SetWindowTextW(self.edit_hwnd, PCWSTR(empty.as_ptr()));
            }
        }
    }

    fn spawn_task(&mut self, hwnd: HWND, prompt: String) {
        if prompt.is_empty() {
            return;
        }
        {
            let mut st = self.shared.lock().unwrap();
            if st.busy {
                return;
            }
            if self.ks.is_stopped() {
                st.is_error = true;
                st.status_text = self.lang.bar_stopped().to_string();
                return;
            }
            st.busy = true;
            st.is_error = false;
            st.status_text = self.lang.bar_running().to_string();
        }
        self.clear_input();
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }

        let shared = self.shared.clone();
        let ks = self.ks.clone();
        let hwnd_raw = hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("panefly-bar-task".to_string())
            .spawn(move || {
                // Fast Layer-0 local command check first (no API call).
                let local = parse_local_command(&prompt);
                let result_text = match local {
                    Some(LocalAction::Stop) => {
                        ks.trigger("bar");
                        Ok("Stopped (Layer-0)".to_string())
                    }
                    Some(act) => Ok(format!("Layer-0: {act:?}")),
                    None => {
                        let cfg = Config::load();
                        if !cfg.has_api_key() {
                            Err("TEAMBUFF_API_KEY missing".to_string())
                        } else {
                            let rt = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build();
                            match rt {
                                Ok(rt) => rt.block_on(async {
                                    let brain = HttpStreamBrain::new(cfg)
                                        .map_err(|e| redact_secrets(&e.to_string()))?;
                                    let img = capture_once(0)
                                        .ok()
                                        .and_then(|f| f.to_data_url_jpeg(65, Some(640)).ok());
                                    let els = list_foreground_elements(40)
                                        .map(|s| format_elements_compact(&s.elements))
                                        .unwrap_or_default();
                                    let url = img.as_ref().map(|(u, _, _)| u.as_str());
                                    let size = img.as_ref().map(|(_, w, h)| (*w, *h));
                                    let mut spoken = Vec::new();
                                    let (cmds, metrics) = brain
                                        .stream_step(&prompt, &els, url, size, true, None, |cmd| {
                                            if ks.is_stopped() {
                                                return;
                                            }
                                            if let ActionCmd::Say { text: ref s } = cmd {
                                                let mut st = shared.lock().unwrap();
                                                st.status_text = s.clone();
                                                unsafe {
                                                    let _ = PostMessageW(
                                                        HWND(hwnd_raw as *mut c_void),
                                                        WM_BAR_UPDATE,
                                                        WPARAM(0),
                                                        LPARAM(0),
                                                    );
                                                }
                                            }
                                        })
                                        .await
                                        .map_err(|e| redact_secrets(&e.to_string()))?;
                                    for c in cmds {
                                        match c {
                                            ActionCmd::Say { text: s }
                                            | ActionCmd::Done { summary: s } => {
                                                if !s.is_empty() {
                                                    spoken.push(s);
                                                }
                                            }
                                            other => spoken.push(format!("{other:?}")),
                                        }
                                    }
                                    if spoken.is_empty() {
                                        Ok(format!("Done ({:.0} ms)", metrics.total_ms))
                                    } else {
                                        Ok(spoken.join(" · "))
                                    }
                                }),
                                Err(e) => Err(e.to_string()),
                            }
                        }
                    }
                };

                {
                    let mut st = shared.lock().unwrap();
                    st.busy = false;
                    match result_text {
                        Ok(txt) => {
                            st.is_error = false;
                            st.last_reply = txt.clone();
                            st.status_text = txt;
                        }
                        Err(err) => {
                            st.is_error = true;
                            st.status_text = err;
                        }
                    }
                }
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut c_void),
                        WM_BAR_UPDATE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
    }

    fn spawn_viewer(&self) {
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(exe);
            cmd.args([
                "sandbox",
                "view",
                "--lang",
                self.lang.code().to_ascii_lowercase().as_str(),
            ]);
            let _ = cmd.spawn();
        }
    }

    fn render(
        &mut self,
        hdc_target: windows::Win32::Graphics::Gdi::HDC,
        cw: i32,
        ch: i32,
        simulated_input: Option<&str>,
        return_bgra: bool,
    ) -> Option<Vec<u8>> {
        let cw = cw.max(1);
        let ch = ch.max(1);
        let (busy, status_text, is_error) = {
            let st = self.shared.lock().unwrap();
            (st.busy, st.status_text.clone(), st.is_error)
        };
        let buttons = layout_bar_buttons(cw, self.lang, self.mode, busy);
        self.buttons = buttons.clone();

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
                // Main background (#161B22 in BGR)
                fill_rect_bgra(buf, cw, ch, 0, 0, cw, ch, [0x22, 0x1B, 0x16]);
                // Header strip (#1F2630)
                fill_rect_bgra(buf, cw, ch, 0, 0, cw, HEADER_H, [0x2D, 0x24, 0x1C]);
                fill_rect_bgra(buf, cw, ch, 0, HEADER_H - 1, cw, 1, [0x3D, 0x36, 0x30]);
                // Outer frame border
                draw_border_bgra(buf, cw, ch, 0, 0, cw, ch, [0x4A, 0x40, 0x38]);

                // Status dot
                let dot = if is_error {
                    [0x47, 0x47, 0xE5]
                } else if busy {
                    [0x33, 0xB3, 0xF5]
                } else {
                    [0x59, 0xC7, 0x3F]
                };
                fill_rect_bgra(buf, cw, ch, 12, (HEADER_H - 8) / 2, 8, 8, dot);

                // Input box well (#0D1117)
                let (ex, ey, ew, eh) = edit_rect(cw);
                fill_rect_bgra(
                    buf,
                    cw,
                    ch,
                    ex - 2,
                    ey - 2,
                    ew + 4,
                    eh + 4,
                    [0x17, 0x11, 0x0D],
                );
                draw_border_bgra(
                    buf,
                    cw,
                    ch,
                    ex - 2,
                    ey - 2,
                    ew + 4,
                    eh + 4,
                    [0x4A, 0x40, 0x38],
                );

                // Buttons
                for b in &buttons {
                    let hovered = self.hover_btn == Some(b.id);
                    let is_run = b.id == BarBtnId::Run;
                    let fill = if is_run && busy {
                        [0x32, 0x2E, 0x99]
                    } else if is_run {
                        [0xA8, 0x62, 0x1F]
                    } else if hovered {
                        [0x42, 0x38, 0x2F]
                    } else {
                        [0x30, 0x28, 0x22]
                    };
                    let border = if hovered || is_run {
                        [0xFF, 0xA0, 0x2E]
                    } else {
                        [0x4A, 0x40, 0x38]
                    };
                    fill_rect_bgra(buf, cw, ch, b.x, b.y, b.w, b.h, fill);
                    draw_border_bgra(buf, cw, ch, b.x, b.y, b.w, b.h, border);
                }
            }

            let old_font = if self.bold_font != 0 {
                SelectObject(hdc_mem, HGDIOBJ(self.bold_font as *mut c_void))
            } else {
                Default::default()
            };
            SetBkMode(hdc_mem, TRANSPARENT);
            SetTextColor(hdc_mem, COLORREF(0x00F4EFEA));
            let mut title_rc = RECT {
                left: 26,
                top: 0,
                right: 180,
                bottom: HEADER_H,
            };
            let mut title_u16: Vec<u16> = "Panefly".encode_utf16().collect();
            DrawTextW(
                hdc_mem,
                &mut title_u16,
                &mut title_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            if self.ui_font != 0 {
                SelectObject(hdc_mem, HGDIOBJ(self.ui_font as *mut c_void));
            }
            for b in &buttons {
                let mut brc = RECT {
                    left: b.x,
                    top: b.y,
                    right: b.x + b.w,
                    bottom: b.y + b.h,
                };
                let mut u16_lbl: Vec<u16> = b.label.encode_utf16().collect();
                DrawTextW(
                    hdc_mem,
                    &mut u16_lbl,
                    &mut brc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }

            // Optional simulated text inside the input well (used by headless smoke check).
            if let Some(txt) = simulated_input {
                let (ex, ey, ew, eh) = edit_rect(cw);
                let mut irc = RECT {
                    left: ex + 6,
                    top: ey,
                    right: ex + ew - 6,
                    bottom: ey + eh,
                };
                SetTextColor(hdc_mem, COLORREF(0x00C2B7AD));
                let mut u16_in: Vec<u16> = txt.encode_utf16().collect();
                DrawTextW(
                    hdc_mem,
                    &mut u16_in,
                    &mut irc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }

            // Bottom status / reply line
            SetTextColor(
                hdc_mem,
                COLORREF(if is_error { 0x007575F2 } else { 0x00C7BDB3 }),
            );
            let mut src = RECT {
                left: 14,
                top: HEADER_H + 46,
                right: cw - 14,
                bottom: ch - 4,
            };
            let mut st_u16: Vec<u16> = status_text.encode_utf16().collect();
            DrawTextW(
                hdc_mem,
                &mut st_u16,
                &mut src,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            if self.ui_font != 0 || self.bold_font != 0 {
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

impl Drop for BarState {
    fn drop(&mut self) {
        unsafe {
            if self.ui_font != 0 {
                let _ = DeleteObject(HGDIOBJ(self.ui_font as *mut c_void));
            }
            if self.bold_font != 0 {
                let _ = DeleteObject(HGDIOBJ(self.bold_font as *mut c_void));
            }
            if self.edit_brush != 0 {
                let _ = DeleteObject(HGDIOBJ(self.edit_brush as *mut c_void));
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

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd).unwrap_or_default();
    let ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut BarState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &*ptr;
    if msg == WM_KEYDOWN && wparam.0 as u16 == VK_RETURN.0 {
        let _ = PostMessageW(parent, WM_BAR_SUBMIT, WPARAM(0), LPARAM(0));
        return LRESULT(0);
    }
    if msg == WM_CHAR && wparam.0 as u16 == b'\r' as u16 {
        return LRESULT(0);
    }
    let orig: windows::Win32::UI::WindowsAndMessaging::WNDPROC =
        std::mem::transmute(state.orig_edit_proc);
    CallWindowProcW(orig, hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BarState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_BAR_UPDATE => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_BAR_SUBMIT => {
            let prompt = state.read_input_text();
            state.spawn_task(hwnd, prompt);
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut c_void);
            SetTextColor(hdc, COLORREF(0x00F4EFEA));
            SetBkColor(hdc, COLORREF(0x0017110D));
            LRESULT(state.edit_brush)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = state.render(hdc, rc.right - rc.left, rc.bottom - rc.top, None, false);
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
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let px = low_i16(lparam);
            let py = high_i16(lparam);
            if let Some(btn) = state.buttons.iter().find(|b| b.contains(px, py)).cloned() {
                match btn.id {
                    BarBtnId::Close => {
                        let _ = DestroyWindow(hwnd);
                    }
                    BarBtnId::LangToggle => {
                        state.lang = state.lang.toggle();
                        let mut st = state.shared.lock().unwrap();
                        if !st.busy && st.last_reply.is_empty() && !st.is_error {
                            st.status_text = state.lang.bar_idle_hint().to_string();
                        }
                        drop(st);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    BarBtnId::ModeToggle => {
                        state.mode = match state.mode {
                            BarMode::Sandbox => BarMode::Screen,
                            BarMode::Screen => BarMode::Sandbox,
                        };
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    BarBtnId::View => state.spawn_viewer(),
                    BarBtnId::Run => {
                        let busy = state.shared.lock().unwrap().busy;
                        if busy {
                            state.ks.trigger("bar button");
                            let mut st = state.shared.lock().unwrap();
                            st.status_text = state.lang.bar_stopped().to_string();
                        } else {
                            let prompt = state.read_input_text();
                            state.spawn_task(hwnd, prompt);
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    BarBtnId::Speak => {
                        let txt = {
                            let st = state.shared.lock().unwrap();
                            if !st.last_reply.is_empty() {
                                st.last_reply.clone()
                            } else {
                                st.status_text.clone()
                            }
                        };
                        voice::speak_async(txt);
                    }
                }
                return LRESULT(0);
            }
            if py < HEADER_H {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                let _ = SendMessageW(
                    hwnd,
                    WM_NCLBUTTONDOWN,
                    WPARAM(HTCAPTION as usize),
                    LPARAM(0),
                );
            }
            LRESULT(0)
        }
        WM_CLOSE => {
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

fn create_bar_window(lang: Lang, show: bool) -> Result<(HWND, HWND)> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class_name = wide_nul("PaneflyFloatingBar");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(bar_wnd_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let scr_w = GetSystemMetrics(SM_CXSCREEN);
        let scr_h = GetSystemMetrics(SM_CYSCREEN);
        let x = ((scr_w - BAR_W) / 2).max(0);
        let y = (scr_h - BAR_H - 72).max(0);
        let title = wide_nul("Panefly");
        let ex_style = if show {
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_APPWINDOW
        } else {
            WS_EX_TOOLWINDOW
        };
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CLIPCHILDREN,
            x,
            y,
            BAR_W,
            BAR_H,
            None,
            None,
            hinst,
            None,
        )?;
        if hwnd.is_invalid() {
            return Err(anyhow!("CreateWindowExW for floating bar failed"));
        }

        let (ex, ey, ew, eh) = edit_rect(BAR_W);
        let edit_class = wide_nul("EDIT");
        let placeholder = wide_nul(lang.bar_placeholder());
        let edit_hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(edit_class.as_ptr()),
            PCWSTR(placeholder.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            ex + 4,
            ey + 5,
            ew - 8,
            eh - 10,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(EDIT_ID as isize as *mut c_void),
            hinst,
            None,
        )?;
        Ok((hwnd, edit_hwnd))
    }
}

pub fn run_bar(lang: Lang) -> Result<()> {
    let ks = KillSwitch::new();
    ks.start_hotkey_listener();
    let (hwnd, edit_hwnd) = create_bar_window(lang, true)?;
    let mut state = Box::new(BarState::new(lang, ks));
    state.edit_hwnd = edit_hwnd;
    let state_ptr = &mut *state as *mut BarState;

    unsafe {
        if state.ui_font != 0 {
            let _ = SendMessageW(
                edit_hwnd,
                WM_SETFONT,
                WPARAM(state.ui_font as usize),
                LPARAM(1),
            );
        }
        state.orig_edit_proc = SetWindowLongPtrW(
            edit_hwnd,
            GWLP_WNDPROC,
            edit_subclass_proc as *const () as isize,
        );
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }

    drop(state);
    Ok(())
}

/// Headless smoke test: renders the exact floating bar surface to PNG without calling `ShowWindow`.
pub fn smoke_test_bar(out_path: &str, lang: Lang) -> Result<serde_json::Value> {
    let ks = KillSwitch::new();
    let (hwnd, _edit_hwnd) = create_bar_window(lang, false)?;
    let mut state = BarState::new(lang, ks);
    state.hover_btn = Some(BarBtnId::View);
    let bgra = unsafe {
        let hdc = windows::Win32::Graphics::Gdi::GetDC(hwnd);
        let res = state.render(hdc, BAR_W, BAR_H, Some(lang.bar_placeholder()), true);
        windows::Win32::Graphics::Gdi::ReleaseDC(hwnd, hdc);
        let _ = DestroyWindow(hwnd);
        res.ok_or_else(|| anyhow!("failed to render floating bar DIB"))?
    };
    let mut rgb = vec![0u8; (BAR_W * BAR_H * 3) as usize];
    for i in 0..(BAR_W * BAR_H) as usize {
        rgb[i * 3] = bgra[i * 4 + 2];
        rgb[i * 3 + 1] = bgra[i * 4 + 1];
        rgb[i * 3 + 2] = bgra[i * 4];
    }
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_raw(BAR_W as u32, BAR_H as u32, rgb)
        .ok_or_else(|| anyhow!("bad bar image"))?;
    let path = PathBuf::from(out_path);
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    img.save(&path)?;

    let btn_count = state.buttons.len();
    Ok(json!({
        "ok": true,
        "shown_on_screen": false,
        "out": out_path,
        "lang": lang.code(),
        "size": [BAR_W, BAR_H],
        "buttons": btn_count
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bar_layout_no_overlap() {
        let btns = layout_bar_buttons(BAR_W, Lang::En, BarMode::Sandbox, false);
        assert_eq!(btns.len(), 6);
        assert!(btns.iter().all(|b| b.x >= 0 && b.x + b.w <= BAR_W));
        assert!(btns.iter().any(|b| b.label == "Run"));
        assert!(btns.iter().any(|b| b.label == "EN"));
        let btns_ru = layout_bar_buttons(BAR_W, Lang::Ru, BarMode::Screen, true);
        assert!(btns_ru.iter().any(|b| b.label == "Стоп"));
        assert!(btns_ru.iter().any(|b| b.label == "RU"));
    }
}
