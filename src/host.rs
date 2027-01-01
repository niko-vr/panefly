//! The `sandbox_*` MCP tools, run by the process that owns the shared hidden desktop.

use base64::Engine;
use serde_json::{json, Value};
use std::sync::Mutex;

use crate::safety::{redact_secrets, requires_human_confirm, KillSwitch};
use crate::sandbox::Sandbox;
use crate::uia::format_elements_compact;

pub fn text_ok(s: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": s }],
        "isError": false
    })
}

pub fn text_err(s: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": redact_secrets(&s) }],
        "isError": true
    })
}

pub const DEFAULT_DESKTOP: &str = "PaneflyAgent";

pub fn ensure_started(slot: &mut Option<Sandbox>) -> anyhow::Result<&Sandbox> {
    if slot.is_none() {
        *slot = Some(Sandbox::start(DEFAULT_DESKTOP, 1280, 800)?);
    }
    slot.as_ref()
        .ok_or_else(|| anyhow::anyhow!("hidden desktop is not running"))
}

/// Tools that change something on the desktop; refused after an emergency stop.
pub fn acts(name: &str) -> bool {
    matches!(
        name,
        "sandbox_launch"
            | "sandbox_click_element"
            | "sandbox_click_xy"
            | "sandbox_scroll"
            | "sandbox_set_value"
            | "sandbox_type_text"
            | "sandbox_hotkey"
    )
}

pub fn run_tool(sandbox: &Mutex<Option<Sandbox>>, name: &str, args: &Value) -> Value {
    let ks = KillSwitch::new();
    if acts(name) && ks.is_stopped() {
        return text_err(ks.refusal());
    }
    match name {
        "sandbox_start" => {
            let dname = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(DEFAULT_DESKTOP);
            let w = args.get("width").and_then(|v| v.as_u64()).unwrap_or(1280) as u32;
            let h = args.get("height").and_then(|v| v.as_u64()).unwrap_or(800) as u32;
            let mut g = sandbox.lock().unwrap();
            if let Some(sb) = g.as_ref() {
                match sb.status() {
                    Ok(st) => text_ok(
                        serde_json::to_string_pretty(
                            &json!({"already_running": true, "status": st}),
                        )
                        .unwrap_or_default(),
                    ),
                    Err(e) => text_err(e.to_string()),
                }
            } else {
                match Sandbox::start(dname, w, h) {
                    Ok(sb) => {
                        let st = sb.status().ok();
                        *g = Some(sb);
                        text_ok(
                            serde_json::to_string_pretty(&json!({"started": true, "status": st}))
                                .unwrap_or_default(),
                        )
                    }
                    Err(e) => text_err(format!("sandbox_start failed: {e}")),
                }
            }
        }
        "sandbox_status" => {
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.status() {
                    Ok(st) => text_ok(serde_json::to_string_pretty(&st).unwrap_or_default()),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_ok(json!({"active": false}).to_string()),
            }
        }
        "sandbox_launch" => {
            let exe = args
                .get("exe")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let argv: Vec<String> = args
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let cwd = args
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let wait_ms = args.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(2500);
            let mut g = sandbox.lock().unwrap();
            match ensure_started(&mut g) {
                Ok(sb) => match sb.launch(exe, argv, cwd, wait_ms) {
                    Ok(res) => text_ok(serde_json::to_string_pretty(&res).unwrap_or_default()),
                    Err(e) => text_err(e.to_string()),
                },
                Err(e) => text_err(format!("sandbox_start failed: {e}")),
            }
        }
        "sandbox_windows" => {
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.list_windows() {
                    Ok(ws) => text_ok(serde_json::to_string_pretty(&ws).unwrap_or_default()),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_capture" => {
            let mw = args
                .get("max_width")
                .and_then(|v| v.as_u64())
                .unwrap_or(1280) as u32;
            let q = args
                .get("quality")
                .and_then(|v| v.as_u64())
                .unwrap_or(78)
                .clamp(20, 95) as u8;
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.capture() {
                    Ok(frame) => match frame.encode_jpeg(q, Some(mw)) {
                        Ok((jpg, w, h)) => {
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&jpg);
                            let summary = json!({
                                "backend": frame.meta.backend,
                                "note": frame.meta.dxgi_note,
                                "source_size": [frame.width, frame.height],
                                "encoded_size": [w, h],
                                "jpeg_bytes": jpg.len(),
                                "capture_ms": (frame.meta.capture_ms * 10.0).round() / 10.0,
                                "blackout_count": frame.meta.blackout_count,
                                "frame_hash": format!("{:016x}", frame.meta.frame_hash),
                            });
                            json!({
                                "content": [
                                    { "type": "text", "text": summary.to_string() },
                                    { "type": "image", "data": b64, "mimeType": "image/jpeg" }
                                ],
                                "isError": false
                            })
                        }
                        Err(e) => text_err(format!("jpeg encode error: {e}")),
                    },
                    Err(e) => text_err(format!("sandbox capture error: {e}")),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_elements" => {
            let hwnd = args
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .map(|v| v as isize);
            let max_items = args.get("max_items").and_then(|v| v.as_u64()).unwrap_or(80) as usize;
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.elements(hwnd, max_items) {
                    Ok((snap, backend)) => {
                        let compact = format_elements_compact(&snap.elements);
                        text_ok(format!(
                            "backend={backend} hwnd={} title=\"{}\" count={}\n{}",
                            snap.hwnd,
                            snap.title,
                            snap.elements.len(),
                            compact
                        ))
                    }
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_click_element" => {
            let hwnd = args
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .map(|v| v as isize);
            let id = args.get("id").and_then(|v| v.as_u64()).map(|v| v as usize);
            let nm = args
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.press_element(hwnd, id, nm) {
                    Ok((el, backend)) => text_ok(
                        serde_json::to_string(&json!({"backend": backend, "element": el}))
                            .unwrap_or_default(),
                    ),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_click_xy" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let btn = args
                .get("button")
                .and_then(|v| v.as_str())
                .unwrap_or("left");
            let clicks = args.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.click_xy(x, y, btn, clicks) {
                    Ok(win) => text_ok(serde_json::to_string(&win).unwrap_or_default()),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_move_cursor" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.move_cursor(x, y) {
                    Ok((cx, cy)) => text_ok(format!(
                        "sandbox cursor moved to ({cx},{cy}) on {}",
                        sb.desktop_name()
                    )),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_scroll" => {
            let delta = args
                .get("delta_lines")
                .and_then(|v| v.as_i64())
                .unwrap_or(-5) as i32;
            let x = args.get("x").and_then(|v| v.as_i64()).map(|v| v as i32);
            let y = args.get("y").and_then(|v| v.as_i64()).map(|v| v as i32);
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.scroll(delta, x, y) {
                    Ok(hwnd) => text_ok(format!("sandbox scrolled {delta} on hwnd={hwnd}")),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_set_value" => {
            let hwnd = args
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .map(|v| v as isize);
            let id = args.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(reason) = requires_human_confirm(text) {
                return text_err(format!("blocked pending human confirm ({reason})"));
            }
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.set_value(hwnd, id, text) {
                    Ok((el, backend)) => text_ok(
                        serde_json::to_string(&json!({"backend": backend, "element": el}))
                            .unwrap_or_default(),
                    ),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_type_text" => {
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let hwnd = args
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .map(|v| v as isize);
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.type_text(text, hwnd) {
                    Ok((target, n)) => text_ok(format!("sandbox typed {n} chars to hwnd={target}")),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_hotkey" => {
            let combo = args.get("combo").and_then(|v| v.as_str()).unwrap_or("");
            let hwnd = args
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .map(|v| v as isize);
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.hotkey(combo, hwnd) {
                    Ok(note) => text_ok(note),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_read_text" => {
            let hwnd = args
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .map(|v| v as isize);
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.read_text(hwnd) {
                    Ok((target, txt)) => text_ok(
                        serde_json::to_string(&json!({"hwnd": target, "text": txt}))
                            .unwrap_or_default(),
                    ),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_guide_circle" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let r = args.get("radius").and_then(|v| v.as_i64()).unwrap_or(36) as i32;
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.guide_circle(x, y, r) {
                    Ok(()) => text_ok(format!("sandbox guide circle set at ({x},{y}) r={r}")),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started".to_string()),
            }
        }
        "sandbox_stop" => {
            let mut g = sandbox.lock().unwrap();
            let pids = g.take().map(|s| s.stop()).unwrap_or_default();
            text_ok(
                serde_json::to_string(&json!({"stopped": true, "terminated_pids": pids}))
                    .unwrap_or_default(),
            )
        }
        _ => text_err(format!("unknown tool: {name}")),
    }
}
