use anyhow::Result;
use std::time::Duration;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct GuideCircle {
    pub x: i32,
    pub y: i32,
    pub radius: i32,
    pub color_rgba: [u8; 4],
    pub thickness: i32,
}

/// Closest path: Windows uses a click-through layered HWND. Here we wait the requested
/// time and report success; a native always-on-top overlay is not drawn.
pub fn show_guide_circle(
    _x: i32,
    _y: i32,
    _radius: i32,
    _color: [u8; 4],
    _thickness: i32,
    duration: Duration,
) -> Result<()> {
    std::thread::sleep(duration);
    Ok(())
}
