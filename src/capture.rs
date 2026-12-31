use anyhow::{anyhow, Result};
use base64::Engine;
use image::{codecs::jpeg::JpegEncoder, ColorType, ImageBuffer, Rgb};
use serde::Serialize;
use std::io::Cursor;
use std::time::Instant;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};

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
    /// Tightly packed RGB24 pixels (width * height * 3)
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

    pub fn to_data_url_jpeg(&self, quality: u8, max_width: Option<u32>) -> Result<(String, u32, u32)> {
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

fn apply_blackouts(rgb: &mut [u8], width: u32, height: u32, rects: &[BlackoutRect]) {
    let w = width as i32;
    let h = height as i32;
    for r in rects {
        let x0 = r.left.clamp(0, w);
        let y0 = r.top.clamp(0, h);
        let x1 = r.right.clamp(0, w);
        let y1 = r.bottom.clamp(0, h);
        for y in y0..y1 {
            let row_start = (y as usize * width as usize + x0 as usize) * 3;
            let row_end = (y as usize * width as usize + x1 as usize) * 3;
            if row_end <= rgb.len() {
                rgb[row_start..row_end].fill(0);
            }
        }
    }
}

pub struct DxgiCapturer {
    output_index: usize,
    _device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    left: i32,
    top: i32,
}

impl DxgiCapturer {
    pub fn open(output_index: usize) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut idx = 0usize;
            let mut found: Option<(IDXGIAdapter1, IDXGIOutput1, RECT)> = None;
            for a in 0.. {
                let adapter = match factory.EnumAdapters1(a) {
                    Ok(ad) => ad,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                for o in 0.. {
                    let output = match adapter.EnumOutputs(o) {
                        Ok(out) => out,
                        Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                        Err(e) => return Err(e.into()),
                    };
                    if idx == output_index {
                        let desc = output.GetDesc()?;
                        let out1: IDXGIOutput1 = output.cast()?;
                        found = Some((adapter, out1, desc.DesktopCoordinates));
                        break;
                    }
                    idx += 1;
                }
                if found.is_some() {
                    break;
                }
            }
            let (adapter, output1, rect) =
                found.ok_or_else(|| anyhow!("DXGI output index {output_index} not found"))?;
            let adapter_base: IDXGIAdapter = adapter.cast()?;
            let fls = [
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut device = None;
            let mut ctx = None;
            let mut got_fl = D3D_FEATURE_LEVEL_11_0;
            D3D11CreateDevice(
                &adapter_base,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&fls),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut got_fl),
                Some(&mut ctx),
            )?;
            let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned None"))?;
            let ctx = ctx.ok_or_else(|| anyhow!("D3D11 context returned None"))?;
            let dupl = output1.DuplicateOutput(&device)?;
            let width = (rect.right - rect.left).max(1) as u32;
            let height = (rect.bottom - rect.top).max(1) as u32;
            Ok(Self {
                output_index,
                _device: device,
                ctx,
                dupl,
                staging: None,
                width,
                height,
                left: rect.left,
                top: rect.top,
            })
        }
    }

    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Option<RawFrame>> {
        let t0 = Instant::now();
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            let mut got_frame = false;
            for attempt in 0..3 {
                let wait = if attempt == 0 { timeout_ms } else { 100 };
                match self.dupl.AcquireNextFrame(wait, &mut info, &mut res) {
                    Ok(()) => {
                        if info.LastPresentTime == 0 && attempt < 2 {
                            // Pointer-only or initial empty frame; release and wait for actual image frame.
                            res = None;
                            let _ = self.dupl.ReleaseFrame();
                            continue;
                        }
                        got_frame = true;
                        break;
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                        return Err(anyhow!("DXGI_ERROR_ACCESS_LOST"))
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            if !got_frame {
                return Ok(None);
            }
            let result = (|| -> Result<RawFrame> {
                let res = res.ok_or_else(|| anyhow!("missing DXGI frame resource"))?;
                let tex: ID3D11Texture2D = res.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                let need_staging = match &self.staging {
                    None => true,
                    Some(st) => {
                        let mut sd = D3D11_TEXTURE2D_DESC::default();
                        st.GetDesc(&mut sd);
                        sd.Width != desc.Width || sd.Height != desc.Height || sd.Format != desc.Format
                    }
                };
                if need_staging {
                    desc.Usage = D3D11_USAGE_STAGING;
                    desc.BindFlags = 0;
                    desc.MiscFlags = 0;
                    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    let mut stg = None;
                    self._device.CreateTexture2D(&desc, None, Some(&mut stg))?;
                    self.staging = stg;
                }
                let staging = self.staging.as_ref().unwrap();
                self.ctx.CopyResource(staging, &tex);

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.ctx
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let w = desc.Width;
                let h = desc.Height;
                self.width = w;
                self.height = h;
                let pitch = mapped.RowPitch as usize;
                let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h as usize);
                let mut rgb = vec![0u8; (w * h * 3) as usize];
                for y in 0..h as usize {
                    let srow = &src[y * pitch..];
                    let drow = &mut rgb[y * w as usize * 3..(y + 1) * w as usize * 3];
                    for x in 0..w as usize {
                        let b = srow[x * 4];
                        let g = srow[x * 4 + 1];
                        let r = srow[x * 4 + 2];
                        drow[x * 3] = r;
                        drow[x * 3 + 1] = g;
                        drow[x * 3 + 2] = b;
                    }
                }
                self.ctx.Unmap(staging, 0);

                let blackouts = find_blackout_rects(
                    self.left,
                    self.top,
                    self.left + w as i32,
                    self.top + h as i32,
                );
                apply_blackouts(&mut rgb, w, h, &blackouts);
                let hash = fast_frame_hash(&rgb);
                let meta = CaptureMeta {
                    backend: "dxgi".to_string(),
                    dxgi_note: Some(format!(
                        "fmt={} last_present={} accum={}",
                        desc.Format.0, info.LastPresentTime, info.AccumulatedFrames
                    )),
                    width: w,
                    height: h,
                    monitor_index: self.output_index,
                    monitor_left: self.left,
                    monitor_top: self.top,
                    capture_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    blackout_count: blackouts.len(),
                    blackouts,
                    frame_hash: hash,
                };
                Ok(RawFrame {
                    width: w,
                    height: h,
                    rgb,
                    meta,
                })
            })();
            let _ = self.dupl.ReleaseFrame();
            result.map(Some)
        }
    }
}

/// Fast GDI fallback for static desktops (where DXGI returns timeout because no pixel changed)
/// or environments where DuplicateOutput is temporarily unavailable.
pub fn capture_gdi(monitor_index: usize) -> Result<RawFrame> {
    let t0 = Instant::now();
    let mons = enumerate_monitors();
    let mon = mons
        .get(monitor_index)
        .or_else(|| mons.iter().find(|m| m.primary))
        .or_else(|| mons.first())
        .ok_or_else(|| anyhow!("no monitors found"))?;
    let w = mon.width.max(1) as u32;
    let h = mon.height.max(1) as u32;

    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.is_invalid() {
            return Err(anyhow!("GetDC(NULL) failed"));
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let hbm = CreateCompatibleBitmap(hdc_screen, w as i32, h as i32);
        let old = SelectObject(hdc_mem, hbm);
        let blit_ok = BitBlt(
            hdc_mem,
            0,
            0,
            w as i32,
            h as i32,
            hdc_screen,
            mon.left,
            mon.top,
            SRCCOPY,
        );

        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w as i32;
        bi.bmiHeader.biHeight = -(h as i32); // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            hdc_mem,
            hbm,
            0,
            h,
            Some(bgra.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        blit_ok?;
        if lines == 0 {
            return Err(anyhow!("GetDIBits returned 0 lines"));
        }

        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for i in 0..(w * h) as usize {
            rgb[i * 3] = bgra[i * 4 + 2];
            rgb[i * 3 + 1] = bgra[i * 4 + 1];
            rgb[i * 3 + 2] = bgra[i * 4];
        }

        let blackouts = find_blackout_rects(mon.left, mon.top, mon.right, mon.bottom);
        apply_blackouts(&mut rgb, w, h, &blackouts);
        let hash = fast_frame_hash(&rgb);
        let meta = CaptureMeta {
            backend: "gdi".to_string(),
            dxgi_note: None,
            width: w,
            height: h,
            monitor_index: mon.index,
            monitor_left: mon.left,
            monitor_top: mon.top,
            capture_ms: t0.elapsed().as_secs_f64() * 1000.0,
            blackout_count: blackouts.len(),
            blackouts,
            frame_hash: hash,
        };
        Ok(RawFrame {
            width: w,
            height: h,
            rgb,
            meta,
        })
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

/// Capture one frame preferring DXGI Desktop Duplication, falling back to GDI on static timeout/error
/// or if DXGI returns an uninitialized all-black initial frame.
pub fn capture_once(monitor_index: usize) -> Result<RawFrame> {
    let note = match DxgiCapturer::open(monitor_index) {
        Ok(mut dxgi) => match dxgi.acquire(300) {
            Ok(Some(frame)) if !is_all_black(&frame.rgb) => return Ok(frame),
            Ok(Some(frame)) => format!(
                "dxgi returned all-black initial frame ({}), fell back to gdi",
                frame.meta.dxgi_note.unwrap_or_default()
            ),
            Ok(None) => "dxgi static timeout (300ms), fell back to gdi".to_string(),
            Err(e) => format!("dxgi acquire error: {e}"),
        },
        Err(e) => format!("dxgi open error: {e}"),
    };
    let mut frame = capture_gdi(monitor_index)?;
    frame.meta.dxgi_note = Some(note);
    Ok(frame)
}
