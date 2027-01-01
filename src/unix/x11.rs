//! Minimal X11 helpers used by the Linux capture, input, and window backends.

#![cfg(target_os = "linux")]

use anyhow::{anyhow, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

pub struct X11 {
    pub conn: RustConnection,
    pub root: Window,
    pub width: u16,
    pub height: u16,
}

impl X11 {
    pub fn connect(display: Option<&str>) -> Result<Self> {
        let (conn, screen_num) = x11rb::connect(display)
            .map_err(|e| anyhow!("X11 connect failed ({display:?}): {e}"))?;
        let screen = &conn.setup().roots[screen_num];
        Ok(Self {
            root: screen.root,
            width: screen.width_in_pixels,
            height: screen.height_in_pixels,
            conn,
        })
    }

    pub fn default() -> Result<Self> {
        Self::connect(None)
    }
}

pub fn atom(conn: &RustConnection, name: &[u8]) -> Result<Atom> {
    Ok(conn.intern_atom(false, name)?.reply()?.atom)
}

pub fn window_title(conn: &RustConnection, win: Window) -> String {
    if let Ok(utf8) = atom(conn, b"_NET_WM_NAME") {
        if let Ok(utf8_str) = atom(conn, b"UTF8_STRING") {
            if let Ok(reply) = conn.get_property(false, win, utf8, utf8_str, 0, 1024) {
                if let Ok(prop) = reply.reply() {
                    if !prop.value.is_empty() {
                        return String::from_utf8_lossy(&prop.value).into_owned();
                    }
                }
            }
        }
    }
    if let Ok(reply) = conn.get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 1024) {
        if let Ok(prop) = reply.reply() {
            return String::from_utf8_lossy(&prop.value).into_owned();
        }
    }
    String::new()
}

pub fn window_class(conn: &RustConnection, win: Window) -> String {
    if let Ok(reply) = conn.get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256) {
        if let Ok(prop) = reply.reply() {
            return String::from_utf8_lossy(&prop.value)
                .replace('\0', " ")
                .trim()
                .to_string();
        }
    }
    String::new()
}

pub fn list_windows(x: &X11) -> Result<Vec<(Window, String, String, i16, i16, u16, u16)>> {
    let tree = x.conn.query_tree(x.root)?.reply()?;
    let mut out = Vec::new();
    for win in tree.children {
        let Ok(attr) = x.conn.get_window_attributes(win)?.reply() else {
            continue;
        };
        if attr.map_state != MapState::VIEWABLE {
            continue;
        }
        let Ok(geom) = x.conn.get_geometry(win)?.reply() else {
            continue;
        };
        let title = window_title(&x.conn, win);
        let class = window_class(&x.conn, win);
        if title.is_empty() && class.is_empty() {
            continue;
        }
        out.push((win, title, class, geom.x, geom.y, geom.width, geom.height));
    }
    Ok(out)
}

pub fn capture_rgb(x: &X11) -> Result<(u32, u32, Vec<u8>)> {
    let img = x
        .conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            x.root,
            0,
            0,
            x.width,
            x.height,
            !0,
        )?
        .reply()
        .map_err(|e| anyhow!("XGetImage failed: {e}"))?;
    let w = x.width as u32;
    let h = x.height as u32;
    let bpp = (img.depth as usize).max(24) / 8;
    let stride = img.data.len() / h.max(1) as usize;
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h as usize {
        for xpix in 0..w as usize {
            let i = y * stride + xpix * bpp.max(4);
            if i + 2 >= img.data.len() {
                continue;
            }
            // Typical TrueColor ZPixmap is BGRA/BGRX little-endian.
            let o = (y * w as usize + xpix) * 3;
            rgb[o] = img.data[i + 2];
            rgb[o + 1] = img.data[i + 1];
            rgb[o + 2] = img.data[i];
        }
    }
    Ok((w, h, rgb))
}

pub fn cursor_pos(x: &X11) -> Result<(i32, i32)> {
    let p = x.conn.query_pointer(x.root)?.reply()?;
    Ok((p.root_x as i32, p.root_y as i32))
}

pub fn warp(x: &X11, px: i32, py: i32) -> Result<()> {
    x.conn
        .warp_pointer(x11rb::NONE, x.root, 0, 0, 0, 0, px as i16, py as i16)?;
    x.conn.flush()?;
    Ok(())
}

pub fn fake_button(x: &X11, button: u8, press: bool) -> Result<()> {
    let kind = if press { 4u8 } else { 5u8 };
    x.conn.xtest_fake_input(kind, button, 0, x.root, 0, 0, 0)?;
    x.conn.flush()?;
    Ok(())
}

pub fn fake_key(x: &X11, keycode: u8, press: bool) -> Result<()> {
    let kind = if press { 2u8 } else { 3u8 };
    x.conn.xtest_fake_input(kind, keycode, 0, x.root, 0, 0, 0)?;
    x.conn.flush()?;
    Ok(())
}

pub fn keycode_for_keysym(x: &X11, keysym: u32) -> Option<u8> {
    let setup = x.conn.setup();
    let min = setup.min_keycode;
    let max = setup.max_keycode;
    let count = max - min + 1;
    let mapping = x.conn.get_keyboard_mapping(min, count).ok()?.reply().ok()?;
    let per = mapping.keysyms_per_keycode as usize;
    for (i, chunk) in mapping.keysyms.chunks(per).enumerate() {
        if chunk.iter().any(|&k| k == keysym) {
            return Some(min + i as u8);
        }
    }
    None
}
