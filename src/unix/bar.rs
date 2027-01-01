//! Closest path to the Win32 floating bar: a terminal prompt that runs the same commands.

use anyhow::Result;
use serde_json::json;
use std::io::{BufRead, Write};

use crate::i18n::Lang;
use crate::safety::KillSwitch;

pub const BAR_W: i32 = 660;
pub const BAR_H: i32 = 108;

pub fn run_bar(lang: Lang) -> Result<()> {
    let ks = KillSwitch::new();
    println!(
        "panefly ui ({}) — type a command, empty line quits. Native Win32 bar is Windows-only.",
        lang.code()
    );
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    loop {
        if ks.is_stopped() {
            println!("{}", ks.refusal());
        }
        print!("panefly> ");
        stdout.flush()?;
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() || line == "quit" || line == "exit" {
            break;
        }
        if let Some(local) = crate::router::parse_local_command(line) {
            println!("{}", json!({ "layer": 0, "action": local }));
            continue;
        }
        println!("queued: {line} (use `panefly run` for a model step)");
    }
    Ok(())
}

pub fn smoke_test_bar(out_path: &str, lang: Lang) -> Result<serde_json::Value> {
    let img = image::RgbImage::from_pixel(BAR_W as u32, BAR_H as u32, image::Rgb([22, 27, 34]));
    if let Some(p) = std::path::Path::new(out_path).parent() {
        let _ = std::fs::create_dir_all(p);
    }
    img.save(out_path)?;
    Ok(json!({
        "ok": true,
        "shown_on_screen": false,
        "out": out_path,
        "lang": lang.code(),
        "size": [BAR_W, BAR_H],
        "buttons": 0,
        "note": "Win32 floating bar renderer is Windows-only; wrote a placeholder PNG"
    }))
}
