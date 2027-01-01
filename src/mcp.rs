//! Minimal pure-Rust stdio JSON-RPC 2.0 MCP server for OpenCode and other MCP clients.

use anyhow::Result;
use base64::Engine;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::sync::Mutex;
use std::time::Duration;

use crate::brain::http_stream::HttpStreamBrain;
use crate::brain::ActionCmd;
use crate::capture::capture_once;
use crate::config::Config;
use crate::display::{enumerate_monitors, init_dpi_v2, probe_vdd};
use crate::input::{click_xy, hotkey, scroll, type_unicode};
use crate::overlay::show_guide_circle;
use crate::router::{parse_local_command, LocalAction};
use crate::safety::{redact_secrets, requires_human_confirm, KillSwitch};
use crate::sandbox::Sandbox;
use crate::uia::{
    format_elements_compact, invoke_element_by_id, invoke_element_by_name, list_elements_for_hwnd,
    list_foreground_elements, set_element_value,
};

pub async fn run_stdio_mcp() -> Result<()> {
    init_dpi_v2();
    let ks = KillSwitch::new();
    let _esc_guard = ks.start_double_esc_listener(Duration::from_millis(450));
    let config = Config::load();
    let sandbox: Mutex<Option<Sandbox>> = Mutex::new(None);

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                writeln!(stdout, "{err_resp}")?;
                stdout.flush()?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(json!({}));

        // Notifications have no id and expect no reply.
        if id.is_none() || method.starts_with("notifications/") {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "panefly",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let result = handle_tool(name, &args, &config, &ks, &sandbox).await;
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                })
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") }
            }),
        };

        writeln!(stdout, "{response}")?;
        stdout.flush()?;
    }

    ks.disarm();
    Ok(())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "screen_capture",
            "description": "Capture a monitor via DXGI Desktop Duplication (with GDI fallback) and automatic blackout of password/bank windows.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "monitor_index": { "type": "integer", "default": 0 },
                    "max_width": { "type": "integer", "default": 1280 },
                    "quality": { "type": "integer", "default": 75 }
                }
            }
        },
        {
            "name": "screen_elements",
            "description": "List numbered interactive Windows UI Automation elements (#1..#N) for the foreground window or a specified hwnd.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" },
                    "max_items": { "type": "integer", "default": 80 }
                }
            }
        },
        {
            "name": "click_element",
            "description": "Invoke/toggle a UIA element by #N (1-based) or name without moving the physical mouse cursor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" },
                    "id": { "type": "integer" },
                    "name": { "type": "string" }
                }
            }
        },
        {
            "name": "set_value",
            "description": "Set text on a UIA element #N using ValuePattern without moving mouse or using clipboard.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" },
                    "id": { "type": "integer" },
                    "text": { "type": "string" }
                },
                "required": ["id", "text"]
            }
        },
        {
            "name": "click_xy",
            "description": "Click screen coordinates (x, y) using SendInput with optional cursor restore.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string", "default": "left" },
                    "clicks": { "type": "integer", "default": 1 },
                    "restore_cursor": { "type": "boolean", "default": true }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "type_text",
            "description": "Type arbitrary Unicode text (Russian Cyrillic, Ё, «», ₽, emoji) using KEYEVENTF_UNICODE independent of keyboard layout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" }
                },
                "required": ["text"]
            }
        },
        {
            "name": "hotkey",
            "description": "Send a layout-independent physical virtual-key shortcut (e.g. ctrl+c, ctrl+v, ctrl+a, alt+tab).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "combo": { "type": "string" }
                },
                "required": ["combo"]
            }
        },
        {
            "name": "scroll",
            "description": "Scroll mouse wheel at current cursor position (negative delta scrolls down).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "delta_lines": { "type": "integer", "default": -5 }
                }
            }
        },
        {
            "name": "guide_circle",
            "description": "Draw a non-activating click-through Guide ring overlay at (x, y) for duration_ms without stealing focus.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "radius": { "type": "integer", "default": 36 },
                    "duration_ms": { "type": "integer", "default": 1200 }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "local_command",
            "description": "Execute a Layer 0 instant local command in Russian or English (<50ms, no LLM).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "hwnd": { "type": "integer" }
                },
                "required": ["command"]
            }
        },
        {
            "name": "list_monitors",
            "description": "Enumerate monitors with DPI scale and Parsec VDD driver status.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "run_task",
            "description": "Run one streaming teambuff step (Layer 1) on the current screen + UIA tree. Defaults to guide_only=true for safety.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "goal": { "type": "string" },
                    "monitor_index": { "type": "integer", "default": 0 },
                    "guide_only": { "type": "boolean", "default": true },
                    "model": { "type": "string" }
                },
                "required": ["goal"]
            }
        },
        {
            "name": "stop_agent",
            "description": "Trigger or reset the emergency stop kill-switch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reset": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "sandbox_start",
            "description": "Start an isolated hidden Win32 desktop (`CreateDesktopW`) with its own cursor, focus, and internal clipboard. Never hijacks the user's screen, mouse, keyboard, or focus.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "default": "PaneflyAgent" },
                    "width": { "type": "integer", "default": 1280 },
                    "height": { "type": "integer", "default": 800 }
                }
            }
        },
        {
            "name": "sandbox_status",
            "description": "Get status of the isolated hidden agent desktop (active, cursor, focused hwnd, PIDs).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "sandbox_launch",
            "description": "Launch an executable strictly inside the isolated hidden agent desktop (invisible to the user, cannot steal focus).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "exe": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" }, "default": [] },
                    "cwd": { "type": "string" },
                    "wait_ms": { "type": "integer", "default": 2500 }
                },
                "required": ["exe"]
            }
        },
        {
            "name": "sandbox_windows",
            "description": "List visible windows inside the isolated hidden agent desktop.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "sandbox_capture",
            "description": "Capture the isolated hidden agent desktop canvas via PrintWindow (with agent cursor and sensitive-window blackout).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_width": { "type": "integer", "default": 1280 },
                    "quality": { "type": "integer", "default": 78 }
                }
            }
        },
        {
            "name": "sandbox_elements",
            "description": "List interactive elements inside the isolated hidden agent desktop (UIA with Win32 child fallback).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" },
                    "max_items": { "type": "integer", "default": 80 }
                }
            }
        },
        {
            "name": "sandbox_click_element",
            "description": "Press an element by #N or name inside the isolated hidden agent desktop (UIA or Win32 BM_CLICK).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" },
                    "id": { "type": "integer" },
                    "name": { "type": "string" }
                }
            }
        },
        {
            "name": "sandbox_click_xy",
            "description": "Click (x, y) inside the isolated hidden agent desktop via PostMessageW (moves only the agent's virtual cursor).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string", "default": "left" },
                    "clicks": { "type": "integer", "default": 1 }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "sandbox_move_cursor",
            "description": "Move only the agent's virtual cursor inside the isolated hidden desktop (never touches the user's physical mouse).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "sandbox_scroll",
            "description": "Send WM_MOUSEWHEEL inside the isolated hidden agent desktop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "delta_lines": { "type": "integer", "default": -5 },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" }
                }
            }
        },
        {
            "name": "sandbox_set_value",
            "description": "Set text on an element #N inside the isolated hidden agent desktop via UIA ValuePattern or WM_SETTEXT.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" },
                    "id": { "type": "integer" },
                    "text": { "type": "string" }
                },
                "required": ["id", "text"]
            }
        },
        {
            "name": "sandbox_type_text",
            "description": "Type Unicode/Cyrillic text (Ё, «», ₽) strictly into the isolated hidden agent desktop via WM_CHAR (never touches user focus or SendInput).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "hwnd": { "type": "integer" }
                },
                "required": ["text"]
            }
        },
        {
            "name": "sandbox_hotkey",
            "description": "Send a shortcut (ctrl+a/c/x/v use sandbox-internal clipboard; others use PostMessageW) inside the isolated hidden agent desktop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "combo": { "type": "string" },
                    "hwnd": { "type": "integer" }
                },
                "required": ["combo"]
            }
        },
        {
            "name": "sandbox_read_text",
            "description": "Read text from an editable control inside the isolated hidden agent desktop via WM_GETTEXT.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" }
                }
            }
        },
        {
            "name": "sandbox_guide_circle",
            "description": "Draw a Guide ring overlay directly onto the isolated hidden agent desktop canvas.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "radius": { "type": "integer", "default": 36 }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "sandbox_stop",
            "description": "Terminate processes launched in the isolated hidden agent desktop and close the desktop handle.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

fn text_ok(s: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": s }],
        "isError": false
    })
}

fn text_err(s: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": redact_secrets(&s) }],
        "isError": true
    })
}

async fn handle_tool(
    name: &str,
    args: &Value,
    config: &Config,
    ks: &KillSwitch,
    sandbox: &Mutex<Option<Sandbox>>,
) -> Value {
    match name {
        "list_monitors" => {
            let mons = enumerate_monitors();
            let vdd = probe_vdd();
            let out = json!({ "monitors": mons, "parsec_vdd": vdd, "stopped": ks.is_stopped() });
            text_ok(serde_json::to_string_pretty(&out).unwrap_or_default())
        }
        "stop_agent" => {
            if args.get("reset").and_then(|v| v.as_bool()).unwrap_or(false) {
                ks.reset();
                text_ok("kill-switch reset".to_string())
            } else {
                ks.trigger();
                text_ok("kill-switch triggered".to_string())
            }
        }
        "screen_capture" => {
            let idx = args
                .get("monitor_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let mw = args
                .get("max_width")
                .and_then(|v| v.as_u64())
                .unwrap_or(1280) as u32;
            let q = args
                .get("quality")
                .and_then(|v| v.as_u64())
                .unwrap_or(75)
                .clamp(20, 95) as u8;
            match capture_once(idx) {
                Ok(frame) => match frame.encode_jpeg(q, Some(mw)) {
                    Ok((jpg, w, h)) => {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpg);
                        let summary = json!({
                            "backend": frame.meta.backend,
                            "dxgi_note": frame.meta.dxgi_note,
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
                Err(e) => text_err(format!("capture error: {e}")),
            }
        }
        "screen_elements" => {
            let max_items = args.get("max_items").and_then(|v| v.as_u64()).unwrap_or(80) as usize;
            let res = match args.get("hwnd").and_then(|v| v.as_i64()) {
                Some(h) => list_elements_for_hwnd(h as isize, max_items),
                None => list_foreground_elements(max_items),
            };
            match res {
                Ok(snap) => {
                    let compact = format_elements_compact(&snap.elements);
                    text_ok(format!(
                        "hwnd={} title=\"{}\" count={}\n{}",
                        snap.hwnd,
                        snap.title,
                        snap.elements.len(),
                        compact
                    ))
                }
                Err(e) => text_err(format!("uia error: {e}")),
            }
        }
        "click_element" => {
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
            let hwnd = match args.get("hwnd").and_then(|v| v.as_i64()) {
                Some(h) => h as isize,
                None => match list_foreground_elements(1) {
                    Ok(s) => s.hwnd,
                    Err(e) => return text_err(format!("no target window: {e}")),
                },
            };
            let res = if let Some(id) = args.get("id").and_then(|v| v.as_u64()) {
                invoke_element_by_id(hwnd, id as usize, 120)
            } else if let Some(nm) = args.get("name").and_then(|v| v.as_str()) {
                invoke_element_by_name(hwnd, nm, 120)
            } else {
                return text_err("provide either id (#N) or name".to_string());
            };
            match res {
                Ok(el) => text_ok(serde_json::to_string(&el).unwrap_or_default()),
                Err(e) => text_err(format!("click_element error: {e}")),
            }
        }
        "set_value" => {
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
            let hwnd = match args.get("hwnd").and_then(|v| v.as_i64()) {
                Some(h) => h as isize,
                None => match list_foreground_elements(1) {
                    Ok(s) => s.hwnd,
                    Err(e) => return text_err(format!("no target window: {e}")),
                },
            };
            let id = args.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(reason) = requires_human_confirm(text) {
                return text_err(format!("blocked pending human confirm ({reason})"));
            }
            match set_element_value(hwnd, id, text, 120) {
                Ok(el) => text_ok(serde_json::to_string(&el).unwrap_or_default()),
                Err(e) => text_err(format!("set_value error: {e}")),
            }
        }
        "click_xy" => {
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let btn = args
                .get("button")
                .and_then(|v| v.as_str())
                .unwrap_or("left");
            let clicks = args.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
            let restore = args
                .get("restore_cursor")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            match click_xy(x, y, btn, clicks, restore) {
                Ok(()) => text_ok(format!("clicked ({x},{y}) {btn} x{clicks}")),
                Err(e) => text_err(format!("click_xy error: {e}")),
            }
        }
        "type_text" => {
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            match type_unicode(text) {
                Ok(()) => text_ok(format!("typed {} chars", text.chars().count())),
                Err(e) => text_err(format!("type_text error: {e}")),
            }
        }
        "hotkey" => {
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
            let combo = args.get("combo").and_then(|v| v.as_str()).unwrap_or("");
            match hotkey(combo) {
                Ok(()) => text_ok(format!("sent hotkey {combo}")),
                Err(e) => text_err(format!("hotkey error: {e}")),
            }
        }
        "scroll" => {
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
            let delta = args
                .get("delta_lines")
                .and_then(|v| v.as_i64())
                .unwrap_or(-5) as i32;
            match scroll(delta) {
                Ok(()) => text_ok(format!("scrolled {delta}")),
                Err(e) => text_err(format!("scroll error: {e}")),
            }
        }
        "guide_circle" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let r = args.get("radius").and_then(|v| v.as_i64()).unwrap_or(36) as i32;
            let dur = args
                .get("duration_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(1200)
                .min(10_000);
            match show_guide_circle(x, y, r, [46, 160, 255, 220], 4, Duration::from_millis(dur)) {
                Ok(()) => text_ok(format!("guide circle shown at ({x},{y}) r={r} for {dur}ms")),
                Err(e) => text_err(format!("guide_circle error: {e}")),
            }
        }
        "local_command" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            match parse_local_command(cmd) {
                Some(LocalAction::Stop) => {
                    ks.trigger();
                    text_ok("stopped".to_string())
                }
                Some(LocalAction::ClearOverlay) => text_ok("overlay cleared".to_string()),
                Some(LocalAction::Scroll { delta_lines }) => match scroll(delta_lines) {
                    Ok(()) => text_ok(format!("local scroll {delta_lines}")),
                    Err(e) => text_err(e.to_string()),
                },
                Some(LocalAction::Hotkey { combo }) => match hotkey(&combo) {
                    Ok(()) => text_ok(format!("local hotkey {combo}")),
                    Err(e) => text_err(e.to_string()),
                },
                Some(LocalAction::TypeText { text }) => match type_unicode(&text) {
                    Ok(()) => text_ok(format!("local typed {} chars", text.chars().count())),
                    Err(e) => text_err(e.to_string()),
                },
                Some(LocalAction::PressById { id }) => {
                    let hwnd = args
                        .get("hwnd")
                        .and_then(|v| v.as_i64())
                        .map(|v| v as isize);
                    let target =
                        match hwnd.or_else(|| list_foreground_elements(1).ok().map(|s| s.hwnd)) {
                            Some(h) => h,
                            None => return text_err("no target window".to_string()),
                        };
                    match invoke_element_by_id(target, id, 120) {
                        Ok(el) => text_ok(format!("pressed #{} {}", el.id, el.name)),
                        Err(e) => text_err(e.to_string()),
                    }
                }
                Some(LocalAction::PressByName { name }) => {
                    let hwnd = args
                        .get("hwnd")
                        .and_then(|v| v.as_i64())
                        .map(|v| v as isize);
                    let target =
                        match hwnd.or_else(|| list_foreground_elements(1).ok().map(|s| s.hwnd)) {
                            Some(h) => h,
                            None => return text_err("no target window".to_string()),
                        };
                    match invoke_element_by_name(target, &name, 120) {
                        Ok(el) => text_ok(format!("pressed #{} {}", el.id, el.name)),
                        Err(e) => text_err(e.to_string()),
                    }
                }
                None => text_ok("not a layer-0 local command".to_string()),
            }
        }
        "run_task" => {
            let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or("");
            let idx = args
                .get("monitor_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let guide_only = args
                .get("guide_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let model_override = args.get("model").and_then(|v| v.as_str());

            let frame = match capture_once(idx) {
                Ok(f) => f,
                Err(e) => return text_err(format!("capture failed: {e}")),
            };
            let (url, w, h) = match frame.to_data_url_jpeg(70, Some(960)) {
                Ok(v) => v,
                Err(e) => return text_err(format!("encode failed: {e}")),
            };
            let elements_txt = list_foreground_elements(60)
                .map(|s| format_elements_compact(&s.elements))
                .unwrap_or_default();
            let brain = match HttpStreamBrain::new(config.clone()) {
                Ok(b) => b,
                Err(e) => return text_err(format!("brain init failed: {e}")),
            };
            let mut streamed = Vec::new();
            match brain
                .stream_step(
                    goal,
                    &elements_txt,
                    Some(&url),
                    Some((w, h)),
                    guide_only,
                    model_override,
                    |cmd: &ActionCmd| {
                        streamed.push(cmd.clone());
                    },
                )
                .await
            {
                Ok((cmds, metrics)) => {
                    let out = json!({ "commands": cmds, "metrics": metrics });
                    text_ok(serde_json::to_string_pretty(&out).unwrap_or_default())
                }
                Err(e) => text_err(format!("stream_step failed: {e}")),
            }
        }
        "sandbox_start" => {
            let dname = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("PaneflyAgent");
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
            let g = sandbox.lock().unwrap();
            match g.as_ref() {
                Some(sb) => match sb.launch(exe, argv, cwd, wait_ms) {
                    Ok(res) => text_ok(serde_json::to_string_pretty(&res).unwrap_or_default()),
                    Err(e) => text_err(e.to_string()),
                },
                None => text_err("sandbox not started; call sandbox_start first".to_string()),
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
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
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
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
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
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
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
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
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
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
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
            if ks.is_stopped() {
                return text_err("stopped by kill-switch".to_string());
            }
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
