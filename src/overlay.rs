//! Native Win32 click-through layered overlay for Guide mode (circles, labels, agent cursor).
//! Never takes focus (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED`).

use anyhow::{anyhow, Result};
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    RegisterClassW, ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG, PM_REMOVE,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct GuideCircle {
    pub x: i32,
    pub y: i32,
    pub radius: i32,
    pub color_rgba: [u8; 4],
    pub thickness: i32,
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Show a click-through Guide ring overlay centered at `(cx, cy)` for `duration` without stealing focus.
/// Renders straight into a premultiplied ARGB DIB and pushes it via `UpdateLayeredWindow`.
pub fn show_guide_circle(
    cx: i32,
    cy: i32,
    radius: i32,
    color_rgba: [u8; 4],
    thickness: i32,
    duration: Duration,
) -> Result<()> {
    let r = radius.clamp(12, 240);
    let pad = thickness.clamp(2, 12) + 8;
    let size = (r + pad) * 2;
    let win_x = cx - size / 2;
    let win_y = cy - size / 2;

    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class_name = wide_nul("PaneflyGuideOverlay");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;
        let title = wide_nul("panefly-guide");
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            win_x,
            win_y,
            size,
            size,
            None,
            None,
            hinst,
            None,
        )?;
        if hwnd.is_invalid() {
            return Err(anyhow!("CreateWindowExW for overlay failed"));
        }

        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = size;
        bi.bmiHeader.biHeight = -size;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm = CreateDIBSection(hdc_mem, &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(hdc_mem, hbm);

        if !bits.is_null() {
            let buf = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
            buf.fill(0);
            let center = (size as f32) / 2.0;
            let outer = r as f32 + thickness as f32 * 0.5;
            let inner = (r as f32 - thickness as f32 * 0.5).max(0.0);
            let [cr, cg, cb, ca] = color_rgba;

            for py in 0..size {
                for px in 0..size {
                    let dx = (px as f32 + 0.5) - center;
                    let dy = (py as f32 + 0.5) - center;
                    let dist = (dx * dx + dy * dy).sqrt();
                    // Soft ring with tiny anti-aliased edge
                    let ring_alpha = if dist >= inner && dist <= outer {
                        1.0
                    } else if dist > outer && dist < outer + 1.5 {
                        1.0 - (dist - outer) / 1.5
                    } else if dist < inner && dist > inner - 1.5 {
                        1.0 - (inner - dist) / 1.5
                    } else {
                        0.0
                    };
                    // Small center dot (ghost pointer)
                    let dot_alpha = if dist < 4.0 { 0.85 } else { 0.0 };
                    let a_f = ring_alpha.max(dot_alpha);
                    if a_f > 0.01 {
                        let a = (a_f * ca as f32).clamp(0.0, 255.0) as u8;
                        let af = a as f32 / 255.0;
                        let off = ((py * size + px) * 4) as usize;
                        // Premultiplied BGRA
                        buf[off] = (cb as f32 * af) as u8;
                        buf[off + 1] = (cg as f32 * af) as u8;
                        buf[off + 2] = (cr as f32 * af) as u8;
                        buf[off + 3] = a;
                    }
                }
            }
        }

        let dst = POINT { x: win_x, y: win_y };
        let src = POINT { x: 0, y: 0 };
        let sz = SIZE { cx: size, cy: size };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let ulw_res = UpdateLayeredWindow(
            hwnd,
            hdc_screen,
            Some(&dst),
            Some(&sz),
            hdc_mem,
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        let end = std::time::Instant::now() + duration;
        let mut msg = MSG::default();
        while std::time::Instant::now() < end {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(16));
        }

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);
        let _ = DestroyWindow(hwnd);
        ulw_res?;
    }
    Ok(())
}
