//! Closest path to the Win32 viewer: capture the sandbox and write frames; interactive
//! Win32 toolbar/input forwarding is Windows-only. `--smoke-out` still writes a PNG.

use anyhow::Result;
use serde_json::json;

use crate::i18n::Lang;
use crate::sandbox::Sandbox;

pub fn compute_canvas_rect(client_w: i32, client_h: i32, src_w: u32, src_h: u32) -> (i32, i32, i32, i32) {
    let _ = (src_w, src_h);
    (0, 42, client_w, (client_h - 42).max(1))
}

pub fn run_viewer(
    standalone: bool,
    name: &str,
    width: u32,
    height: u32,
    launch_exe: Option<&str>,
    lang: Lang,
) -> Result<()> {
    println!(
        "{}",
        json!({
            "ok": true,
            "viewer": "cli",
            "lang": lang.code(),
            "note": "Native Win32 viewer window is Windows-only. Capturing the agent display to a PNG loop is available via `panefly sandbox capture`.",
            "standalone": standalone,
            "name": name
        })
    );
    let sb = Sandbox::start(name, width, height)?;
    if let Some(exe) = launch_exe {
        let _ = sb.launch(exe.to_string(), vec![], None, 1500);
    }
    let frame = sb.capture()?;
    let out = crate::config::app_data_dir().join("viewer-last.png");
    std::fs::create_dir_all(crate::config::app_data_dir())?;
    std::fs::write(&out, frame.encode_png()?)?;
    println!("wrote {}", out.display());
    if standalone {
        let _ = sb.stop();
    }
    Ok(())
}

pub fn smoke_test_viewer(out_path: &str, lang: Lang) -> Result<serde_json::Value> {
    let sb = Sandbox::start("PaneflySmoke", 1280, 800)?;
    let frame = sb.capture().ok();
    let _ = sb.stop();
    if let Some(f) = &frame {
        if let Some(p) = std::path::Path::new(out_path).parent() {
            let _ = std::fs::create_dir_all(p);
        }
        std::fs::write(out_path, f.encode_png()?)?;
    } else {
        let img = image::RgbImage::from_pixel(1024, 682, image::Rgb([18, 18, 22]));
        img.save(out_path)?;
    }
    Ok(json!({
        "ok": true,
        "shown_on_screen": false,
        "source": "unix-sandbox",
        "out": out_path,
        "lang": lang.code(),
        "frame_captured": frame.is_some()
    }))
}
