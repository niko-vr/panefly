use anyhow::{anyhow, Result};
use base64::Engine;
use image::{codecs::jpeg::JpegEncoder, ColorType, ImageBuffer, Rgb};
use serde::Serialize;
use std::io::Cursor;
use std::time::Instant;

use crate::display::enumerate_monitors;
use crate::safety::{find_blackout_rects, BlackoutRect};

#[derive(Debug, Clone, Serialize)]
pub struct CaptureMeta {
    pub backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dxgi_note: Option<String>,
    pub width: u32,
    pub height: u32,
    pub monitor_index: usize,
    pub monitor_left: i32,
    pub monitor_top: i32,
    pub capture_ms: f64,
    pub blackout_count: usize,
    pub blackouts: Vec<BlackoutRect>,
    pub frame_hash: u64,
}

pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    pub meta: CaptureMeta,
}

impl RawFrame {
    pub fn encode_jpeg(&self, quality: u8, max_width: Option<u32>) -> Result<(Vec<u8>, u32, u32)> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_raw(self.width, self.height, self.rgb.clone())
                .ok_or_else(|| anyhow!("invalid frame buffer size"))?;
        let (out_img, w, h) = if let Some(mw) = max_width {
            if self.width > mw && mw > 0 {
                let nh = ((self.height as f64) * (mw as f64 / self.width as f64)).round() as u32;
                let resized = image::imageops::resize(
                    &img,
                    mw,
                    nh.max(1),
                    image::imageops::FilterType::Triangle,
                );
                let rw = resized.width();
                let rh = resized.height();
                (resized, rw, rh)
            } else {
                (img, self.width, self.height)
            }
        } else {
            (img, self.width, self.height)
        };

        let mut buf = Vec::with_capacity(64 * 1024);
        let mut enc = JpegEncoder::new_with_quality(&mut buf, quality);
        enc.encode(out_img.as_raw(), w, h, ColorType::Rgb8.into())?;
        Ok((buf, w, h))
    }

    pub fn encode_png(&self) -> Result<Vec<u8>> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_raw(self.width, self.height, self.rgb.clone())
                .ok_or_else(|| anyhow!("invalid frame buffer size"))?;
        let mut buf = Cursor::new(Vec::with_capacity(128 * 1024));
        img.write_to(&mut buf, image::ImageFormat::Png)?;
        Ok(buf.into_inner())
    }

    pub fn to_data_url_jpeg(
        &self,
        quality: u8,
        max_width: Option<u32>,
    ) -> Result<(String, u32, u32)> {
        let (bytes, w, h) = self.encode_jpeg(quality, max_width)?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok((format!("data:image/jpeg;base64,{b64}"), w, h))
    }
}

pub fn fast_frame_hash(rgb: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let step = (rgb.len() / 4096).max(3);
    let mut i = 0;
    while i < rgb.len() {
        h ^= rgb[i] as u64;
        h = h.wrapping_mul(0x100000001b3);
        i += step;
    }
    h
}

pub fn frame_diff_ratio(prev: &[u8], curr: &[u8]) -> f32 {
    if prev.len() != curr.len() || prev.is_empty() {
        return 1.0;
    }
    let step = (prev.len() / 8192).max(1) * 3;
    let mut changed = 0usize;
    let mut total = 0usize;
    let mut i = 0;
    while i + 2 < prev.len() {
        let dr = (prev[i] as i32 - curr[i] as i32).abs();
        let dg = (prev[i + 1] as i32 - curr[i + 1] as i32).abs();
        let db = (prev[i + 2] as i32 - curr[i + 2] as i32).abs();
        if dr + dg + db > 24 {
            changed += 1;
        }
        total += 1;
        i += step;
    }
    if total == 0 {
        0.0
    } else {
        changed as f32 / total as f32
    }
}

pub fn is_all_black(rgb: &[u8]) -> bool {
    let step = (rgb.len() / 2048).max(3);
    let mut i = 0;
    while i < rgb.len() {
        if rgb[i] != 0 {
            return false;
        }
        i += step;
    }
    true
}

fn apply_blackouts(rgb: &mut [u8], width: u32, height: u32, rects: &[BlackoutRect]) {
    for r in rects {
        let l = r.left.max(0) as u32;
        let t = r.top.max(0) as u32;
        let rr = (r.right.max(0) as u32).min(width);
        let bb = (r.bottom.max(0) as u32).min(height);
        for y in t..bb {
            for x in l..rr {
                let i = ((y * width + x) * 3) as usize;
                if i + 2 < rgb.len() {
                    rgb[i] = 0;
                    rgb[i + 1] = 0;
                    rgb[i + 2] = 0;
                }
            }
        }
    }
}

pub fn capture_display(display: Option<&str>, monitor_index: usize) -> Result<RawFrame> {
    let t0 = Instant::now();
    let (width, height, mut rgb, backend, note) = grab(display)?;
    let monitors = enumerate_monitors();
    let mon = monitors.get(monitor_index);
    let left = mon.map(|m| m.left).unwrap_or(0);
    let top = mon.map(|m| m.top).unwrap_or(0);
    let right = mon.map(|m| m.right).unwrap_or(width as i32);
    let bottom = mon.map(|m| m.bottom).unwrap_or(height as i32);
    let blackouts = find_blackout_rects(left, top, right, bottom);
    apply_blackouts(&mut rgb, width, height, &blackouts);
    let hash = fast_frame_hash(&rgb);
    Ok(RawFrame {
        width,
        height,
        rgb,
        meta: CaptureMeta {
            backend,
            dxgi_note: note,
            width,
            height,
            monitor_index,
            monitor_left: left,
            monitor_top: top,
            capture_ms: t0.elapsed().as_secs_f64() * 1000.0,
            blackout_count: blackouts.len(),
            blackouts,
            frame_hash: hash,
        },
    })
}

pub fn capture_once(monitor_index: usize) -> Result<RawFrame> {
    capture_display(None, monitor_index)
}

fn grab(display: Option<&str>) -> Result<(u32, u32, Vec<u8>, String, Option<String>)> {
    #[cfg(target_os = "linux")]
    {
        match crate::x11::X11::connect(display).and_then(|x| crate::x11::capture_rgb(&x)) {
            Ok((w, h, rgb)) => {
                return Ok((
                    w,
                    h,
                    rgb,
                    "x11-getimage".into(),
                    Some("DXGI Desktop Duplication is Windows-only; captured with X11 GetImage".into()),
                ))
            }
            Err(e) => {
                if let Ok(frame) = grab_via_command(display) {
                    return Ok(frame);
                }
                return Err(anyhow!(
                    "screen capture failed: {e}. Need an X11 DISPLAY (Wayland portal capture is not wired)"
                ));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = display;
        return grab_macos();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = display;
        Err(anyhow!("unsupported platform for capture"))
    }
}

fn grab_via_command(display: Option<&str>) -> Result<(u32, u32, Vec<u8>, String, Option<String>)> {
    let tmp = std::env::temp_dir().join(format!("panefly-cap-{}.png", std::process::id()));
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args(["-y", "-loglevel", "error", "-f", "x11grab", "-frames:v", "1"]);
    if let Some(d) = display.or(std::env::var("DISPLAY").ok().as_deref()) {
        cmd.args(["-i", d]);
    } else {
        return Err(anyhow!("no DISPLAY"));
    }
    cmd.arg(&tmp);
    let status = cmd.status()?;
    if !status.success() {
        return Err(anyhow!("ffmpeg x11grab failed"));
    }
    let img = image::open(&tmp)?.to_rgb8();
    let _ = std::fs::remove_file(&tmp);
    Ok((
        img.width(),
        img.height(),
        img.into_raw(),
        "ffmpeg-x11grab".into(),
        Some("X11 GetImage failed; used ffmpeg x11grab".into()),
    ))
}

#[cfg(target_os = "macos")]
fn grab_macos() -> Result<(u32, u32, Vec<u8>, String, Option<String>)> {
    let tmp = std::env::temp_dir().join(format!("panefly-cap-{}.png", std::process::id()));
    let status = std::process::Command::new("screencapture")
        .args(["-x", "-t", "png"])
        .arg(&tmp)
        .status()?;
    if !status.success() {
        return Err(anyhow!(
            "screencapture failed; grant Screen Recording permission to panefly"
        ));
    }
    let img = image::open(&tmp)?.to_rgb8();
    let _ = std::fs::remove_file(&tmp);
    Ok((
        img.width(),
        img.height(),
        img.into_raw(),
        "macos-screencapture".into(),
        Some("DXGI is Windows-only; captured with screencapture".into()),
    ))
}
