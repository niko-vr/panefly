//! Localhost daemon that owns the one hidden desktop shared by MCP servers, the CLI and the
//! viewer.

use anyhow::{anyhow, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
#[cfg(windows)]
use windows::Win32::System::Threading::CreateMutexW;

use crate::display::{enumerate_monitors, probe_vdd};
use crate::host::{ensure_started, run_tool, DEFAULT_DESKTOP};
use crate::ipc::{door_dir, verify_key_hex, DoorServer, MAX_LINE_BYTES};
use crate::job::{Job, EXEC_JOB_PREFIX};
use crate::safety::KillSwitch;
use crate::sandbox::Sandbox;

const IDLE_EXIT: Duration = Duration::from_secs(10 * 60);

struct State {
    ks: KillSwitch,
    sandbox: Mutex<Option<Sandbox>>,
    connections: AtomicUsize,
    last_used: Mutex<Instant>,
}

/// `idle_exit`: set for a daemon started on demand; it leaves once nothing uses it.
pub fn run(idle_exit: bool) -> Result<()> {
    // Held until the process exits.
    #[cfg(windows)]
    let _instance = {
        let name: Vec<u16> = "Local\\panefly-daemon\0".encode_utf16().collect();
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return Err(anyhow!("a panefly daemon is already running"));
        }
        handle
    };
    #[cfg(unix)]
    let _instance = unix_daemon_lock()?;

    let ks = KillSwitch::new();
    ks.start_hotkey_listener();
    let state = Arc::new(State {
        ks,
        sandbox: Mutex::new(None),
        connections: AtomicUsize::new(0),
        last_used: Mutex::new(Instant::now()),
    });
    let dir = door_dir();
    let server = DoorServer::bind(dir.clone())?;
    eprintln!(
        "panefly daemon listening on 127.0.0.1:{} (door={})",
        server.port,
        dir.display()
    );
    let key = server.key;

    // Headless runs set PANEFLY_NO_TRAY.
    if std::env::var_os("PANEFLY_NO_TRAY").is_none() {
        let (busy, close) = (state.clone(), state.clone());
        crate::tray::spawn(crate::tray::Hooks {
            busy: Box::new(move || {
                let guard = busy.sandbox.try_lock().ok()?;
                let Some(s) = guard.as_ref() else {
                    return Some(false);
                };
                Some(s.process_count() > 0)
            }),
            close_all: Box::new(move || {
                if let Some(s) = close.sandbox.lock().unwrap().take() {
                    s.stop();
                }
            }),
        });
    }

    if idle_exit {
        let state = state.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(20));
            exit_if_idle(&state);
        });
    }

    for stream_res in server.listener.incoming() {
        let Ok(stream) = stream_res else { continue };
        let state = state.clone();
        std::thread::spawn(move || {
            state.connections.fetch_add(1, Ordering::SeqCst);
            serve(&state, &key, stream);
            *state.last_used.lock().unwrap() = Instant::now();
            state.connections.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

fn exit_if_idle(state: &State) {
    let idle = state.connections.load(Ordering::SeqCst) == 0
        && state.last_used.lock().unwrap().elapsed() >= IDLE_EXIT;
    if !idle {
        return;
    }
    let mut guard = state.sandbox.lock().unwrap();
    let busy = guard.as_ref().is_some_and(|s| {
        s.status()
            .map(|st| st.process_count > 0 || st.window_count > 0)
            .unwrap_or(true)
    });
    if !busy {
        if let Some(s) = guard.take() {
            s.stop();
        }
        let _ = std::fs::remove_file(door_dir().join("door"));
        crate::tray::remove();
        std::process::exit(0);
    }
}

fn serve(state: &State, key: &[u8; 32], stream: TcpStream) {
    let mut writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let mut reader = BufReader::new(stream);
    let mut authed = false;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(n) if n > MAX_LINE_BYTES => break,
            Ok(_) => {}
        }
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if !authed {
            let got = val.get("key").and_then(|k| k.as_str()).unwrap_or("");
            if verify_key_hex(key, got) {
                authed = true;
                let _ = writeln!(writer, "{}", json!({"ok": true, "t": "hello"}));
            } else {
                let _ = writeln!(writer, "{}", json!({"ok": false, "err": "bad key"}));
                break;
            }
            continue;
        }
        let resp = handle(state, &val);
        *state.last_used.lock().unwrap() = Instant::now();
        let _ = writeln!(writer, "{resp}");
        let _ = writer.flush();
    }
}

fn not_started() -> Value {
    json!({"ok": false, "err": "sandbox not started"})
}

fn fail(e: impl std::fmt::Display) -> Value {
    json!({"ok": false, "err": e.to_string()})
}

fn with_desktop(state: &State, f: impl FnOnce(&Sandbox) -> Result<Value>) -> Value {
    match state.sandbox.lock().unwrap().as_ref() {
        Some(s) => f(s).unwrap_or_else(fail),
        None => not_started(),
    }
}

fn handle(state: &State, val: &Value) -> Value {
    let str_of = |k: &str| val.get(k).and_then(|v| v.as_str());
    let int = |k: &str| val.get(k).and_then(|v| v.as_i64());
    let uint = |k: &str| val.get(k).and_then(|v| v.as_u64());
    let hwnd = int("hwnd").map(|v| v as isize);
    let x = int("x").unwrap_or(0) as i32;
    let y = int("y").unwrap_or(0) as i32;

    let kind = str_of("t").unwrap_or("");
    // The viewer marks the user's own input, which an emergency stop does not block.
    let by_user = val.get("user").and_then(|v| v.as_bool()) == Some(true);
    let acting = matches!(
        kind,
        "sandbox_launch"
            | "sandbox_adopt"
            | "sandbox_click_xy"
            | "sandbox_scroll"
            | "sandbox_type_text"
            | "sandbox_hotkey"
    );
    if acting && !by_user && state.ks.is_stopped() {
        return fail(state.ks.refusal());
    }
    match kind {
        "ping" => json!({"ok": true, "stopped": state.ks.is_stopped()}),
        "stop" => {
            state.ks.trigger("client");
            json!({"ok": true, "stopped": true})
        }
        "monitors" => json!({"ok": true, "monitors": enumerate_monitors(), "vdd": probe_vdd()}),
        "tool" => {
            let args = val.get("args").cloned().unwrap_or_else(|| json!({}));
            let result = run_tool(&state.sandbox, str_of("name").unwrap_or(""), &args);
            json!({"ok": true, "result": result})
        }
        "sandbox_start" => {
            let name = str_of("name").unwrap_or(DEFAULT_DESKTOP);
            let w = uint("width").unwrap_or(1280) as u32;
            let h = uint("height").unwrap_or(800) as u32;
            let mut guard = state.sandbox.lock().unwrap();
            if let Some(s) = guard.as_ref() {
                match s.status() {
                    Ok(st) => json!({"ok": true, "already_running": true, "status": st}),
                    Err(e) => fail(e),
                }
            } else {
                match Sandbox::start(name, w, h) {
                    Ok(s) => {
                        let st = s.status().ok();
                        *guard = Some(s);
                        json!({"ok": true, "status": st})
                    }
                    Err(e) => fail(e),
                }
            }
        }
        "sandbox_adopt" => {
            let name = str_of("job").unwrap_or("");
            if !name.starts_with(EXEC_JOB_PREFIX) {
                return fail("not an exec job");
            }
            match (state.sandbox.lock().unwrap().as_mut(), Job::open(name)) {
                (Some(s), Ok(job)) => {
                    s.adopt(job);
                    json!({"ok": true})
                }
                (None, _) => not_started(),
                (_, Err(e)) => fail(e),
            }
        }
        "sandbox_status" => match state.sandbox.lock().unwrap().as_ref() {
            Some(s) => match s.status() {
                Ok(st) => json!({"ok": true, "status": st}),
                Err(e) => fail(e),
            },
            None => json!({"ok": true, "status": {"active": false}}),
        },
        "sandbox_windows" => with_desktop(state, |s| {
            Ok(json!({"ok": true, "windows": s.list_windows()?}))
        }),
        "sandbox_launch" => {
            let exe = str_of("exe").unwrap_or("").to_string();
            let args: Vec<String> = val
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let cwd = str_of("cwd").map(|s| s.to_string());
            let wait_ms = uint("wait_ms").unwrap_or(2500);
            let mut guard = state.sandbox.lock().unwrap();
            match ensure_started(&mut guard)
                .and_then(|s| s.acting(by_user, |s| s.launch(exe, args, cwd, wait_ms)))
            {
                Ok(r) => json!({"ok": true, "launch": r}),
                Err(e) => fail(e),
            }
        }
        "sandbox_capture" => {
            let out = str_of("out");
            with_desktop(state, |s| {
                let frame = s.capture()?;
                if let Some(p) = out {
                    let lower = p.to_lowercase();
                    let bytes = if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
                        frame.encode_jpeg(82, None)?.0
                    } else {
                        frame.encode_png()?
                    };
                    std::fs::write(p, bytes)?;
                }
                Ok(json!({"ok": true, "meta": frame.meta}))
            })
        }
        "sandbox_capture_frame" => {
            let q = uint("quality").unwrap_or(76).clamp(25, 95) as u8;
            with_desktop(state, |s| {
                let frame = s.capture()?;
                let st = s.status()?;
                let (jpg, w, h) = frame.encode_jpeg(q, None)?;
                Ok(json!({
                    "ok": true,
                    "width": w,
                    "height": h,
                    "cursor_x": st.cursor_x,
                    "cursor_y": st.cursor_y,
                    "window_count": st.window_count,
                    "desktop_name": st.desktop_name,
                    "capture_ms": frame.meta.capture_ms,
                    "jpeg_b64": base64::engine::general_purpose::STANDARD.encode(&jpg)
                }))
            })
        }
        "sandbox_click_xy" => {
            let button = str_of("button").unwrap_or("left");
            let clicks = uint("clicks").unwrap_or(1) as u32;
            with_desktop(state, |s| {
                let window = s.acting(by_user, |s| s.click_xy(x, y, button, clicks))?;
                Ok(json!({"ok": true, "window": window}))
            })
        }
        "sandbox_move_cursor" => with_desktop(state, |s| {
            let (cx, cy) = s.move_cursor(x, y)?;
            Ok(json!({"ok": true, "cursor": [cx, cy]}))
        }),
        "sandbox_scroll" => {
            let delta = int("delta_lines").unwrap_or(-3) as i32;
            let sx = int("x").map(|v| v as i32);
            let sy = int("y").map(|v| v as i32);
            with_desktop(state, |s| {
                let hwnd = s.acting(by_user, |s| s.scroll(delta, sx, sy))?;
                Ok(json!({"ok": true, "hwnd": hwnd}))
            })
        }
        "sandbox_type_text" => with_desktop(state, |s| {
            let text = str_of("text").unwrap_or("");
            let (h, n) = s.acting(by_user, |s| s.type_text(text, hwnd))?;
            Ok(json!({"ok": true, "hwnd": h, "chars": n}))
        }),
        "sandbox_hotkey" => with_desktop(state, |s| {
            let combo = str_of("combo").unwrap_or("");
            let note = s.acting(by_user, |s| s.hotkey(combo, hwnd))?;
            Ok(json!({"ok": true, "note": note}))
        }),
        "sandbox_stop" => {
            let pids = state
                .sandbox
                .lock()
                .unwrap()
                .take()
                .map(|s| s.stop())
                .unwrap_or_default();
            json!({"ok": true, "terminated_pids": pids})
        }
        _ => json!({"ok": false, "err": "unknown msg"}),
    }
}

#[cfg(unix)]
fn unix_daemon_lock() -> Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let dir = crate::config::app_data_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("daemon.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(&path)?;
    let rc = libc_flock(file.as_raw_fd(), 2 | 4); // LOCK_EX | LOCK_NB
    if rc != 0 {
        return Err(anyhow!("a panefly daemon is already running"));
    }
    Ok(file)
}

#[cfg(unix)]
fn libc_flock(fd: i32, op: i32) -> i32 {
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    unsafe { flock(fd, op) }
}
