use anyhow::{anyhow, Result};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub device_name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub scale_pct: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct VddStatus {
    pub present: bool,
    pub version: Option<u32>,
    pub device_path: Option<String>,
    pub error: Option<String>,
}

pub fn init_dpi_v2() -> bool {
    true
}

pub fn system_dpi() -> u32 {
    96
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(x) = crate::x11::X11::default() {
            return vec![MonitorInfo {
                index: 0,
                device_name: std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()),
                left: 0,
                top: 0,
                right: x.width as i32,
                bottom: x.height as i32,
                width: x.width as i32,
                height: x.height as i32,
                primary: true,
                dpi_x: 96,
                dpi_y: 96,
                scale_pct: 100,
            }];
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok((w, h)) = macos_main_display_size() {
            return vec![MonitorInfo {
                index: 0,
                device_name: "Main".into(),
                left: 0,
                top: 0,
                right: w,
                bottom: h,
                width: w,
                height: h,
                primary: true,
                dpi_x: 96,
                dpi_y: 96,
                scale_pct: 100,
            }];
        }
    }
    Vec::new()
}

pub fn probe_vdd() -> VddStatus {
    VddStatus {
        present: false,
        version: None,
        device_path: None,
        error: Some(
            "Parsec VDD is a Windows driver; Linux and Mac have no equivalent virtual display IOCTL"
                .into(),
        ),
    }
}

pub struct ParsecVddSession;

impl ParsecVddSession {
    pub fn open() -> Result<Self> {
        Err(anyhow!(
            "Parsec VDD is Windows-only; this platform has no virtual display driver interface"
        ))
    }
    pub fn add_display(&mut self) -> Result<u16> {
        Err(anyhow!("Parsec VDD is Windows-only"))
    }
    pub fn remove_display(&mut self, _index: u16) -> Result<()> {
        Err(anyhow!("Parsec VDD is Windows-only"))
    }
    pub fn version(&self) -> Result<u32> {
        Err(anyhow!("Parsec VDD is Windows-only"))
    }
    pub fn add_display_and_wait(&mut self, _timeout_ms: u64) -> Result<(u16, MonitorInfo)> {
        Err(anyhow!("Parsec VDD is Windows-only"))
    }
}

pub fn move_window_to_monitor(_hwnd: isize, _monitor: &MonitorInfo) -> Result<()> {
    Err(anyhow!(
        "moving a window onto a Parsec virtual monitor is Windows-only"
    ))
}

#[cfg(target_os = "macos")]
fn macos_main_display_size() -> Result<(i32, i32)> {
    use core_graphics::display::CGDisplay;
    let d = CGDisplay::main();
    Ok((d.pixels_wide() as i32, d.pixels_high() as i32))
}
