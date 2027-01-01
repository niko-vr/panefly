mod brain;
mod client;
mod config;
mod daemon;
mod host;
mod i18n;
mod ipc;
mod mcp;
mod router;
mod safety;

#[cfg(windows)]
mod bar;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod display;
#[cfg(windows)]
mod exec;
#[cfg(windows)]
mod guard;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod job;
#[cfg(windows)]
mod overlay;
#[cfg(windows)]
mod sandbox;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod viewer;
#[cfg(windows)]
mod voice;

#[cfg(target_os = "linux")]
#[path = "unix/x11.rs"]
mod x11;

#[cfg(not(windows))]
#[path = "unix/bar.rs"]
mod bar;
#[cfg(not(windows))]
#[path = "unix/capture.rs"]
mod capture;
#[cfg(not(windows))]
#[path = "unix/display.rs"]
mod display;
#[cfg(not(windows))]
#[path = "unix/exec.rs"]
mod exec;
#[cfg(not(windows))]
#[path = "unix/guard.rs"]
mod guard;
#[cfg(not(windows))]
#[path = "unix/input.rs"]
mod input;
#[cfg(not(windows))]
#[path = "unix/job.rs"]
mod job;
#[cfg(not(windows))]
#[path = "unix/overlay.rs"]
mod overlay;
#[cfg(not(windows))]
#[path = "unix/sandbox.rs"]
mod sandbox;
#[cfg(not(windows))]
#[path = "unix/shell.rs"]
mod shell;
#[cfg(not(windows))]
#[path = "unix/tray.rs"]
mod tray;
#[cfg(not(windows))]
#[path = "unix/uia.rs"]
mod uia;
#[cfg(not(windows))]
#[path = "unix/viewer.rs"]
mod viewer;
#[cfg(not(windows))]
#[path = "unix/voice.rs"]
mod voice;

use anyhow::{anyhow, Result};
use serde_json::json;
use std::time::{Duration, Instant};

use brain::http_stream::HttpStreamBrain;
use brain::ActionCmd;
use capture::{capture_once, frame_diff_ratio};
use client::Client;
use config::Config;
use display::{enumerate_monitors, init_dpi_v2, probe_vdd, system_dpi, ParsecVddSession};
use input::{click_xy, cursor_pos, hotkey, scroll, type_unicode};
use overlay::show_guide_circle;
use router::{parse_local_command, LocalAction};
use safety::{redact_secrets, requires_human_confirm, KillSwitch};
use sandbox::Sandbox;

use uia::{
    find_window_by_title_substring, format_elements_compact, invoke_element_by_id,
    list_elements_for_hwnd, list_foreground_elements,
};

#[tokio::main]
async fn main() -> Result<()> {
    init_dpi_v2();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("doctor");

    // Commands that act on the screen obey the emergency stop too.
    let has = |i: usize, word: &str| args.get(i).is_some_and(|a| a == word);
    let acts = matches!(cmd, "press" | "type" | "hotkey" | "guide")
        || (cmd == "vdd" && has(1, "test-add"))
        || (cmd == "sandbox"
            && (has(1, "test") || (has(1, "view") && args.iter().any(|a| a == "--launch"))))
        || (cmd == "local"
            && !matches!(
                parse_local_command(&args[1..].join(" ")),
                Some(LocalAction::Stop)
            ));
    let ks = KillSwitch::new();
    if acts && ks.is_stopped() {
        return Err(anyhow!(ks.refusal()));
    }
    // A one-shot command may be the only panefly running: it watches for the stop keys itself.
    if acts || cmd == "run" {
        ks.start_hotkey_listener();
    }

    match cmd {
        "doctor" => cmd_doctor().await,
        "bench" => cmd_bench().await,
        "mcp" => mcp::run_stdio_mcp().await,
        "daemon" => daemon::run(args.iter().any(|a| a == "--idle-exit")),
        "ui" => cmd_ui(&args[1..]),
        "shortcut" => {
            println!("{}", shell::create_desktop_shortcut()?.display());
            Ok(())
        }
        "voice" => cmd_voice(&args[1..]).await,
        "live" => cmd_live(&args[1..]).await,
        "capture" => cmd_capture(&args[1..]),
        "elements" => cmd_elements(&args[1..]),
        "press" => cmd_press(&args[1..]),
        "type" => cmd_type(&args[1..]),
        "hotkey" => cmd_hotkey(&args[1..]),
        "guide" => cmd_guide(&args[1..]),
        "local" => cmd_local(&args[1..]),
        "run" => cmd_run(&args[1..]).await,
        "sandbox" => cmd_sandbox(&args[1..]),
        "vdd" => cmd_vdd(&args[1..]),
        "ping" => cmd_ping(),
        guard::CONSOLE_COMMAND => {
            let encoded = args.get(1).map(String::as_str).unwrap_or("");
            std::process::exit(exec::console(encoded)?)
        }
        "--help" | "-h" | "help" => {
            print_help();
            Ok(())
        }
        _ => {
            eprintln!("unknown command: {cmd}");
            print_help();
            Err(anyhow!("unknown command: {cmd}"))
        }
    }
}

fn print_help() {
    println!(
        "panefly {} — pure Rust desktop AI agent (Windows, Linux, Mac)

Usage:
  panefly doctor                              Check Parsec VDD, DPI, monitors, DXGI/GDI, UIA, teambuff (no secrets printed)
  panefly bench                               Measure capture, UIA, Layer-0, and teambuff streaming latencies
  panefly daemon                              Own the shared hidden desktop (started on demand; ACL + key)
  panefly ui [--lang en|ru] [--smoke-out F]   Open native floating chat bar UI (or headless PNG smoke test)
  panefly shortcut                             Put a Panefly shortcut to the agent screen on the desktop
  panefly voice [status|speak|listen]         Windows SAPI5 TTS + WinMM mic recording / STT upload
  panefly live [status|ask <text...>]         Layer 2 Gemini Live WebSocket client status / single turn
  panefly mcp                                 Run stdio JSON-RPC 2.0 MCP server for OpenCode
  panefly capture [--monitor N] [--out FILE]  Capture screenshot (DXGI->GDI fallback + PrivacyGuard blackout)
  panefly elements [--hwnd H | --title T]     List UIA elements #1..#N
  panefly press --hwnd H --id N               Invoke/toggle UIA element #N without moving mouse
  panefly type <text...>                      Type Unicode text (Cyrillic, Ё, «», ₽) via KEYEVENTF_UNICODE
  panefly hotkey <combo>                      Send layout-independent physical VK shortcut (e.g. ctrl+c)
  panefly guide --x X --y Y [--r R] [--ms M]  Show click-through Guide ring overlay without stealing focus
  panefly local <command...>                  Run Layer-0 instant local command (<50ms, no LLM)
  panefly sandbox test [--out FILE]           Run isolated hidden-desktop self-test (zero screen/mouse/focus/clipboard impact)
  panefly sandbox view [options]              Open native viewer window (--standalone, --lang en|ru, --launch EXE, --smoke-out FILE)
  panefly sandbox launch [--cwd DIR] [--wait MS] <program|url> [args...]  Open on the hidden desktop
  panefly sandbox exec -- <command> [...]     Run a command there with this shell's input, output and exit code
  panefly sandbox <cmd>                       Shared hidden desktop: start|status|windows|capture|stop
  panefly vdd [status|test-add]               Check or test Parsec VDD virtual monitor
  panefly run [--guide|--act] [--model M] <goal...>",
        env!("CARGO_PKG_VERSION")
    );
}

async fn cmd_doctor() -> Result<()> {
    let config = Config::load();
    let dpi = system_dpi();
    let monitors = enumerate_monitors();
    let vdd = probe_vdd();
    let rt = brain::realtime_ws::status(&config.live_model);

    let capture_probe = capture_once(0).map(|f| {
        json!({
            "ok": true,
            "backend": f.meta.backend,
            "dxgi_note": f.meta.dxgi_note,
            "size": [f.width, f.height],
            "capture_ms": (f.meta.capture_ms * 10.0).round() / 10.0,
            "blackout_count": f.meta.blackout_count
        })
    });

    let uia_probe = list_foreground_elements(10).map(|s| {
        json!({
            "ok": true,
            "hwnd": s.hwnd,
            "title": s.title,
            "elements_sampled": s.elements.len()
        })
    });

    let teambuff_probe = if config.has_api_key() {
        match HttpStreamBrain::new(config.clone()) {
            Ok(b) => match b.probe_models().await {
                Ok((status, ids)) => {
                    let live_matches: Vec<&String> = ids
                        .iter()
                        .filter(|id| {
                            let l = id.to_lowercase();
                            l.contains("live") || l.contains("realtime") || l.contains("duplex")
                        })
                        .collect();
                    let rt_paths = b.probe_realtime_paths().await;
                    json!({
                        "ok": true,
                        "http_status": status,
                        "models_count": ids.len(),
                        "models": ids,
                        "live_or_realtime_models": live_matches,
                        "realtime_paths": rt_paths
                    })
                }
                Err(e) => json!({ "ok": false, "error": redact_secrets(&e.to_string()) }),
            },
            Err(e) => json!({ "ok": false, "error": redact_secrets(&e.to_string()) }),
        }
    } else {
        json!({ "ok": false, "error": "api key missing" })
    };

    let report = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "dpi_system": dpi,
        "scale_pct": (dpi * 100) / 96,
        "monitors": monitors,
        "parsec_vdd": vdd,
        "capture": capture_probe.unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
        "uia": uia_probe.unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
        "teambuff": {
            "base_url": config.base_url,
            "key": config.masked_key_status(),
            "fast_model": config.fast_model,
            "fallback_model": config.fallback_model,
            "deep_model": config.deep_model,
            "probe": teambuff_probe
        },
        "voice": voice::voice_status(&config),
        "realtime_layer2": rt
    });

    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn cmd_bench() -> Result<()> {
    let t_cap = Instant::now();
    let frame = capture_once(0)?;
    let cap_ms = t_cap.elapsed().as_secs_f64() * 1000.0;
    let diff_self = frame_diff_ratio(&frame.rgb, &frame.rgb);

    let t_enc = Instant::now();
    let (url, w, h) = frame.to_data_url_jpeg(70, Some(640))?;
    let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;

    let t_uia = Instant::now();
    let uia_snap = list_foreground_elements(60).ok();
    let uia_ms = t_uia.elapsed().as_secs_f64() * 1000.0;

    let t_l0 = Instant::now();
    let parsed = parse_local_command("нажми Сохранить");
    let l0_us = t_l0.elapsed().as_micros();

    let config = Config::load();
    let stream_res = if config.has_api_key() {
        let brain = HttpStreamBrain::new(config.clone())?;
        let els = uia_snap
            .as_ref()
            .map(|s| format_elements_compact(&s.elements))
            .unwrap_or_default();
        match brain
            .stream_step(
                "Describe the active screen with one `say \"...\"` command and finish with `done \"ok\"`.",
                &els,
                Some(&url),
                Some((w, h)),
                true,
                None,
                |_| {},
            )
            .await
        {
            Ok((_cmds, m)) => json!({ "ok": true, "metrics": m }),
            Err(e) => json!({ "ok": false, "error": redact_secrets(&e.to_string()) }),
        }
    } else {
        json!({ "ok": false, "error": "api key missing" })
    };

    let out = json!({
        "capture_backend": frame.meta.backend,
        "dxgi_note": frame.meta.dxgi_note,
        "capture_ms": (cap_ms * 10.0).round() / 10.0,
        "diff_self": diff_self,
        "jpeg_encode_640_ms": (enc_ms * 10.0).round() / 10.0,
        "jpeg_size": [w, h],
        "uia_ms": (uia_ms * 10.0).round() / 10.0,
        "uia_elements": uia_snap.as_ref().map(|s| s.elements.len()).unwrap_or(0),
        "layer0_parse_us": l0_us,
        "layer0_ok": parsed.is_some(),
        "teambuff_stream": stream_res
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

fn cmd_ui(args: &[String]) -> Result<()> {
    let mut lang_override: Option<String> = None;
    let mut smoke_out: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lang" if i + 1 < args.len() => {
                lang_override = Some(args[i + 1].clone());
                i += 2;
            }
            "--smoke-out" if i + 1 < args.len() => {
                smoke_out = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }
    let lang = i18n::Lang::detect(lang_override.as_deref());
    if let Some(out) = smoke_out {
        let res = bar::smoke_test_bar(&out, lang)?;
        println!("{}", serde_json::to_string_pretty(&res)?);
        return Ok(());
    }
    bar::run_bar(lang)
}

async fn cmd_voice(args: &[String]) -> Result<()> {
    let cfg = Config::load();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => {
            println!("{}", serde_json::to_string_pretty(&voice::voice_status(&cfg))?);
            Ok(())
        }
        "speak" => {
            let mut wav_out: Option<String> = None;
            let mut parts = Vec::new();
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--wav" && i + 1 < args.len() {
                    wav_out = Some(args[i + 1].clone());
                    i += 2;
                } else {
                    parts.push(args[i].as_str());
                    i += 1;
                }
            }
            let text = parts.join(" ");
            if text.trim().is_empty() {
                return Err(anyhow!("usage: panefly voice speak [--wav FILE] <text...>"));
            }
            if let Some(p) = wav_out {
                let bytes = voice::speak_to_wav(&text, std::path::Path::new(&p))?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "wav": p,
                        "bytes": bytes,
                        "backend": "windows-sapi5"
                    }))?
                );
            } else {
                voice::speak_blocking(&text)?;
                println!("{}", serde_json::to_string_pretty(&json!({"ok": true, "backend": "windows-sapi5"}))?);
            }
            Ok(())
        }
        "listen" => {
            let mut secs = 4.0f64;
            let mut lang_hint: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--seconds" if i + 1 < args.len() => {
                        secs = args[i + 1].parse().unwrap_or(secs);
                        i += 2;
                    }
                    "--lang" if i + 1 < args.len() => {
                        lang_hint = Some(args[i + 1].clone());
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            let samples = voice::record_mic_pcm16(Duration::from_secs_f64(secs.clamp(0.5, 30.0)))?;
            let rms = voice::rms_energy(&samples);
            let wav = voice::encode_wav_pcm16(&samples, 16_000);
            let text = voice::transcribe_wav(&cfg, &wav, lang_hint.as_deref()).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "samples": samples.len(),
                    "rms": rms,
                    "text": text
                }))?
            );
            Ok(())
        }
        _ => Err(anyhow!("usage: panefly voice [status|speak [--wav FILE] <text...>|listen [--seconds N] [--lang ru|en]]")),
    }
}

async fn cmd_live(args: &[String]) -> Result<()> {
    let cfg = Config::load();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let rt_cfg = brain::realtime_ws::RealtimeConfig::load(&cfg.live_model);
    match sub {
        "status" => {
            println!("{}", serde_json::to_string_pretty(&rt_cfg.status())?);
            Ok(())
        }
        "ask" => {
            let prompt = args[1..].join(" ");
            if prompt.trim().is_empty() {
                return Err(anyhow!("usage: panefly live ask <text...>"));
            }
            let res = brain::realtime_ws::ask_once(
                &rt_cfg,
                "You are Panefly, a concise Windows desktop assistant.",
                &prompt,
                None,
                Duration::from_secs(20),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        _ => Err(anyhow!("usage: panefly live [status|ask <text...>]")),
    }
}

fn cmd_capture(args: &[String]) -> Result<()> {
    let mut mon_idx = 0usize;
    let mut out_path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--monitor" if i + 1 < args.len() => {
                mon_idx = args[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_path = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }
    let frame = capture_once(mon_idx)?;
    if let Some(p) = &out_path {
        if p.to_lowercase().ends_with(".jpg") || p.to_lowercase().ends_with(".jpeg") {
            let (jpg, _, _) = frame.encode_jpeg(80, None)?;
            std::fs::write(p, jpg)?;
        } else {
            let png = frame.encode_png()?;
            std::fs::write(p, png)?;
        }
    }
    println!("{}", serde_json::to_string_pretty(&frame.meta)?);
    Ok(())
}

fn cmd_elements(args: &[String]) -> Result<()> {
    let mut hwnd: Option<isize> = None;
    let mut title: Option<String> = None;
    let mut max_items = 80usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hwnd" if i + 1 < args.len() => {
                hwnd = args[i + 1].parse().ok();
                i += 2;
            }
            "--title" if i + 1 < args.len() => {
                title = Some(args[i + 1].clone());
                i += 2;
            }
            "--max" if i + 1 < args.len() => {
                max_items = args[i + 1].parse().unwrap_or(80);
                i += 2;
            }
            _ => i += 1,
        }
    }
    let target = hwnd.or_else(|| title.as_deref().and_then(find_window_by_title_substring));
    let snap = match target {
        Some(h) => list_elements_for_hwnd(h, max_items)?,
        None => list_foreground_elements(max_items)?,
    };
    println!(
        "hwnd={} title=\"{}\" count={}",
        snap.hwnd,
        snap.title,
        snap.elements.len()
    );
    print!("{}", format_elements_compact(&snap.elements));
    Ok(())
}

fn cmd_press(args: &[String]) -> Result<()> {
    let mut hwnd: Option<isize> = None;
    let mut id: Option<usize> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hwnd" if i + 1 < args.len() => {
                hwnd = args[i + 1].parse().ok();
                i += 2;
            }
            "--id" if i + 1 < args.len() => {
                id = args[i + 1].trim_start_matches('#').parse().ok();
                i += 2;
            }
            _ => i += 1,
        }
    }
    let target = match hwnd.or_else(|| list_foreground_elements(1).ok().map(|s| s.hwnd)) {
        Some(h) => h,
        None => return Err(anyhow!("no target window")),
    };
    let elem_id = id.ok_or_else(|| anyhow!("missing --id N"))?;
    let before = cursor_pos().ok();
    let el = invoke_element_by_id(target, elem_id, 120)?;
    let after = cursor_pos().ok();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "pressed": el,
            "cursor_before": before,
            "cursor_after": after,
            "cursor_moved": before != after
        }))?
    );
    Ok(())
}

fn cmd_type(args: &[String]) -> Result<()> {
    let text = args.join(" ");
    type_unicode(&text)?;
    println!("typed {} chars", text.chars().count());
    Ok(())
}

fn cmd_hotkey(args: &[String]) -> Result<()> {
    let combo = args
        .first()
        .ok_or_else(|| anyhow!("missing hotkey combo"))?;
    hotkey(combo)?;
    println!("sent hotkey {combo}");
    Ok(())
}

fn cmd_guide(args: &[String]) -> Result<()> {
    let mut x = 320i32;
    let mut y = 180i32;
    let mut r = 40i32;
    let mut ms = 1200u64;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--x" if i + 1 < args.len() => {
                x = args[i + 1].parse().unwrap_or(x);
                i += 2;
            }
            "--y" if i + 1 < args.len() => {
                y = args[i + 1].parse().unwrap_or(y);
                i += 2;
            }
            "--r" if i + 1 < args.len() => {
                r = args[i + 1].parse().unwrap_or(r);
                i += 2;
            }
            "--ms" if i + 1 < args.len() => {
                ms = args[i + 1].parse().unwrap_or(ms);
                i += 2;
            }
            _ => i += 1,
        }
    }
    show_guide_circle(x, y, r, [46, 160, 255, 220], 4, Duration::from_millis(ms))?;
    println!("guide circle ({x},{y}) r={r} {ms}ms done");
    Ok(())
}

fn cmd_local(args: &[String]) -> Result<()> {
    let text = args.join(" ");
    let t0 = Instant::now();
    let act = parse_local_command(&text);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "input": text,
            "action": act,
            "parse_ms": ms
        }))?
    );
    Ok(())
}

async fn cmd_run(args: &[String]) -> Result<()> {
    let mut guide_only = true;
    let mut model_override: Option<String> = None;
    let mut goal_parts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--guide" => {
                guide_only = true;
                i += 1;
            }
            "--act" => {
                guide_only = false;
                i += 1;
            }
            "--model" if i + 1 < args.len() => {
                model_override = Some(args[i + 1].clone());
                i += 2;
            }
            other => {
                goal_parts.push(other.to_string());
                i += 1;
            }
        }
    }
    let goal = goal_parts.join(" ");
    if goal.trim().is_empty() {
        return Err(anyhow!("missing goal text"));
    }

    let ks = KillSwitch::new();
    ks.start_hotkey_listener();

    // Check Layer 0 first
    if let Some(local) = parse_local_command(&goal) {
        if !guide_only {
            if ks.is_stopped() && !matches!(local, LocalAction::Stop) {
                return Err(anyhow!(ks.refusal()));
            }
            match &local {
                LocalAction::Scroll { delta_lines } => scroll(*delta_lines)?,
                LocalAction::Hotkey { combo } => hotkey(combo)?,
                LocalAction::TypeText { text } => type_unicode(text)?,
                LocalAction::Stop => ks.trigger("command"),
                _ => {}
            }
        }
        println!("{}", json!({ "layer": 0, "action": local }));
        return Ok(());
    }

    let frame = capture_once(0)?;
    let (url, w, h) = frame.to_data_url_jpeg(72, Some(960))?;
    let elements_txt = list_foreground_elements(60)
        .map(|s| format_elements_compact(&s.elements))
        .unwrap_or_default();
    let config = Config::load();
    let brain = HttpStreamBrain::new(config)?;
    let t_start = Instant::now();
    let (_cmds, metrics) = brain
        .stream_step(
            &goal,
            &elements_txt,
            Some(&url),
            Some((w, h)),
            guide_only,
            model_override.as_deref(),
            |cmd: &ActionCmd| {
                if ks.is_stopped() {
                    return;
                }
                let elapsed = t_start.elapsed().as_secs_f64() * 1000.0;
                eprintln!("[+{elapsed:.0}ms] stream cmd: {cmd:?}");
                if !guide_only {
                    if let Some(reason) = requires_human_confirm(&format!("{cmd:?}")) {
                        eprintln!(
                            "[safety] blocked action pending human confirm ({reason}): {cmd:?}"
                        );
                        return;
                    }
                    match cmd {
                        ActionCmd::Press { id } => {
                            if let Ok(s) = list_foreground_elements(1) {
                                let _ = invoke_element_by_id(s.hwnd, *id, 120);
                            }
                        }
                        ActionCmd::Click {
                            x,
                            y,
                            button,
                            clicks,
                        } => {
                            let sx = ((*x as f64) * (frame.width as f64 / w as f64)).round() as i32;
                            let sy =
                                ((*y as f64) * (frame.height as f64 / h as f64)).round() as i32;
                            let _ = click_xy(sx, sy, button, *clicks, true);
                        }
                        ActionCmd::Type { text } => {
                            let _ = type_unicode(text);
                        }
                        ActionCmd::Hotkey { combo } => {
                            let _ = hotkey(combo);
                        }
                        ActionCmd::Scroll { delta_lines } => {
                            let _ = scroll(*delta_lines);
                        }
                        ActionCmd::Wait { ms } => {
                            std::thread::sleep(Duration::from_millis(*ms));
                        }
                        _ => {}
                    }
                }
            },
        )
        .await?;

    println!("{}", serde_json::to_string_pretty(&metrics)?);
    Ok(())
}

/// Sends one message to the shared desktop's daemon and prints the answer.
fn print_rpc(mut client: Client, payload: serde_json::Value) -> Result<()> {
    let resp = client.request(&payload)?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    match resp.get("ok").and_then(|v| v.as_bool()) {
        Some(true) => Ok(()),
        _ => Err(anyhow!("the request failed")),
    }
}

fn running_daemon() -> Result<Client> {
    Client::connect().map_err(|_| anyhow!("no hidden desktop is running"))
}

/// Flags before the program belong to panefly; everything after it goes to the program.
struct LaunchArgs {
    cwd: Option<String>,
    wait_ms: u64,
    command: Vec<String>,
}

fn launch_args(args: &[String]) -> Result<LaunchArgs> {
    let mut out = LaunchArgs {
        cwd: None,
        wait_ms: 2500,
        command: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--cwd" if i + 1 < args.len() => {
                out.cwd = Some(args[i + 1].clone());
                i += 2;
            }
            "--wait" if i + 1 < args.len() => {
                out.wait_ms = args[i + 1].parse()?;
                i += 2;
            }
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
    }
    out.command = args[i..].to_vec();
    if out.cwd.is_none() {
        out.cwd = Some(std::env::current_dir()?.to_string_lossy().into_owned());
    }
    Ok(out)
}
fn cmd_sandbox(args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "test" => {
            let mut out_path: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--out" && i + 1 < args.len() {
                    out_path = Some(args[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let fg_before = foreground_id();
            let cursor_before = cursor_pos().ok();

            let sb = Sandbox::start("PaneflyAgentTest", 1280, 800)?;
            let np = sb.launch(
                sandbox_test_editor(),
                vec![],
                None,
                3000,
            )?;
            let np_hwnd = np.hwnd.ok_or_else(|| anyhow!("Notepad window did not appear in sandbox"))?;
            let _ = sb.set_window_bounds(np_hwnd, 32, 32, 680, 520);
            std::thread::sleep(Duration::from_millis(200));

            let sample = "Привет, Ёжик «Тест» — 100 ₽!";
            let (np_edit, typed_chars) = sb.type_text(sample, Some(np_hwnd))?;
            std::thread::sleep(Duration::from_millis(120));
            let (_, read_after_type) = sb.read_text(Some(np_edit))?;

            let hk_a = sb.hotkey("ctrl+a", Some(np_edit))?;
            let hk_c = sb.hotkey("ctrl+c", Some(np_edit))?;
            let hk_v = sb.hotkey("ctrl+v", Some(np_edit))?;
            let (_, after_paste) = sb.read_text(Some(np_edit))?;
            let _ = sb.hotkey("ctrl+v", Some(np_edit))?;
            let (_, after_paste2) = sb.read_text(Some(np_edit))?;

            // Launch Calculator alongside Notepad inside the same hidden desktop.
            let calc = sb.launch(
                sandbox_test_calc(),
                vec![],
                None,
                3000,
            )?;
            let calc_hwnd = calc.hwnd;
            let mut calc_info = json!({"launched": calc.pid, "hwnd": calc_hwnd});
            if let Some(ch) = calc_hwnd {
                let _ = sb.move_window(ch, 760, 80);
                std::thread::sleep(Duration::from_millis(250));
                if let Ok((snap, backend)) = sb.elements(Some(ch), 80) {
                    let p7 = sb.press_element(Some(ch), None, Some("7".to_string())).ok();
                    let pp = sb.press_element(Some(ch), None, Some("Сложение".to_string())).ok()
                        .or_else(|| sb.press_element(Some(ch), None, Some("+".to_string())).ok());
                    let p5 = sb.press_element(Some(ch), None, Some("5".to_string())).ok();
                    let pe = sb.press_element(Some(ch), None, Some("Равно".to_string())).ok()
                        .or_else(|| sb.press_element(Some(ch), None, Some("=".to_string())).ok());
                    std::thread::sleep(Duration::from_millis(150));
                    let after_snap = sb.elements(Some(ch), 80).ok().map(|(s, _)| s);
                    let display_texts: Vec<String> = after_snap
                        .as_ref()
                        .map(|s| {
                            s.elements
                                .iter()
                                .filter(|e| e.control_type == "control" && !e.name.is_empty())
                                .map(|e| e.name.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = sb.guide_circle(900, 260, 48);
                    calc_info = json!({
                        "pid": calc.pid,
                        "hwnd": ch,
                        "elements_backend": backend,
                        "elements_count": snap.elements.len(),
                        "press_7": p7.map(|(_, b)| b),
                        "press_plus": pp.map(|(_, b)| b),
                        "press_5": p5.map(|(_, b)| b),
                        "press_eq": pe.map(|(_, b)| b),
                        "display_texts": display_texts
                    });
                }
            }

            let frame = sb.capture()?;
            if let Some(p) = &out_path {
                if p.to_lowercase().ends_with(".jpg") || p.to_lowercase().ends_with(".jpeg") {
                    let (jpg, _, _) = frame.encode_jpeg(85, None)?;
                    std::fs::write(p, jpg)?;
                } else {
                    let png = frame.encode_png()?;
                    std::fs::write(p, png)?;
                }
            }
            let wins = sb.list_windows()?;
            let status = sb.status()?;
            let terminated = sb.stop();

            let fg_after = foreground_id();
            let cursor_after = cursor_pos().ok();

            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "user_screen_untouched": {
                        "foreground_before": fg_before,
                        "foreground_after": fg_after,
                        "foreground_changed": fg_before != fg_after,
                        "cursor_before": cursor_before,
                        "cursor_after": cursor_after,
                        "cursor_moved": cursor_before != cursor_after
                    },
                    "notepad": {
                        "pid": np.pid,
                        "hwnd": np_hwnd,
                        "edit_hwnd": np_edit,
                        "typed_chars": typed_chars,
                        "read_after_type": read_after_type,
                        "exact_match": read_after_type == sample,
                        "hotkeys": [hk_a, hk_c, hk_v],
                        "after_paste": after_paste,
                        "after_paste2": after_paste2
                    },
                    "calc": calc_info,
                    "capture": frame.meta,
                    "windows": wins,
                    "status": status,
                    "terminated_pids": terminated,
                    "saved_out": out_path
                }))?
            );
            Ok(())
        }
        "start" => {
            let name = args.get(1).map(|s| s.as_str()).unwrap_or(host::DEFAULT_DESKTOP);
            print_rpc(
                Client::connect_or_spawn()?,
                json!({"t": "sandbox_start", "name": name}),
            )
        }
        "status" => match Client::connect() {
            Ok(client) => print_rpc(client, json!({"t": "sandbox_status"})),
            Err(_) => {
                println!("{}", json!({"ok": true, "status": {"active": false}}));
                Ok(())
            }
        },
        "windows" => print_rpc(running_daemon()?, json!({"t": "sandbox_windows"})),
        "launch" => {
            let launch = launch_args(&args[1..])?;
            let (exe, rest) = launch.command.split_first().ok_or_else(|| {
                anyhow!("usage: panefly sandbox launch [--cwd DIR] [--wait MS] <program|url> [args...]")
            })?;
            print_rpc(
                Client::connect_or_spawn()?,
                json!({"t": "sandbox_launch", "exe": exe, "args": rest, "cwd": launch.cwd, "wait_ms": launch.wait_ms}),
            )
        }
        "exec" => {
            let rest = &args[1..];
            let rest = rest.strip_prefix(&["--".to_string()]).unwrap_or(rest);
            std::process::exit(exec::run(rest)?);
        }
        "capture" => {
            let mut out = None;
            if let Some(pos) = args.iter().position(|x| x == "--out") {
                // The daemon has its own working directory.
                out = args
                    .get(pos + 1)
                    .map(std::path::absolute)
                    .transpose()?;
            }
            print_rpc(running_daemon()?, json!({"t": "sandbox_capture", "out": out}))
        }        "view" => {
            let mut standalone = false;
            let mut name: Option<String> = None;
            let mut width = 1280u32;
            let mut height = 800u32;
            let mut launch_exe: Option<String> = None;
            let mut smoke_out: Option<String> = None;
            let mut lang_override: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--standalone" => {
                        standalone = true;
                        i += 1;
                    }
                    "--name" if i + 1 < args.len() => {
                        name = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--width" if i + 1 < args.len() => {
                        width = args[i + 1].parse().unwrap_or(width);
                        i += 2;
                    }
                    "--height" if i + 1 < args.len() => {
                        height = args[i + 1].parse().unwrap_or(height);
                        i += 2;
                    }
                    "--launch" if i + 1 < args.len() => {
                        launch_exe = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--smoke-out" if i + 1 < args.len() => {
                        smoke_out = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--lang" if i + 1 < args.len() => {
                        lang_override = Some(args[i + 1].clone());
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            let lang = i18n::Lang::detect(lang_override.as_deref());
            if let Some(out) = smoke_out {
                let res = viewer::smoke_test_viewer(&out, lang)?;
                println!("{}", serde_json::to_string_pretty(&res)?);
                return Ok(());
            }
            let name = name.unwrap_or_else(|| {
                    // A private desktop must not take the shared one's name.
                    if standalone { "PaneflyStandalone" } else { host::DEFAULT_DESKTOP }.to_string()
                });
                viewer::run_viewer(standalone, &name, width, height, launch_exe.as_deref(), lang)
        }
        "stop" => match Client::connect() {
            Ok(client) => print_rpc(client, json!({"t": "sandbox_stop"})),
            Err(_) => {
                println!("{}", json!({"ok": true, "terminated_pids": []}));
                Ok(())
            }
        },
        _ => Err(anyhow!(
            "usage: panefly sandbox [test [--out FILE]|view [--standalone] [--launch EXE] [--smoke-out FILE]|start|status|windows|launch <program|url>|exec -- <command>|capture [--out FILE]|stop]"
        )),
    }
}
fn cmd_vdd(args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => {
            println!("{}", serde_json::to_string_pretty(&probe_vdd())?);
            Ok(())
        }
        "test-add" => {
            let mut vdd = ParsecVddSession::open()?;
            let ver = vdd.version().ok();
            let (idx, mon) = vdd.add_display_and_wait(3000)?;
            let mons = enumerate_monitors();
            vdd.remove_display(idx)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "version": ver,
                    "added_index": idx,
                    "attached_monitor": mon,
                    "monitors_while_attached": mons
                }))?
            );
            Ok(())
        }
        _ => Err(anyhow!("usage: panefly vdd [status|test-add]")),
    }
}

fn cmd_ping() -> Result<()> {
    let resp = Client::connect()?.request(&json!({"t": "ping"}))?;
    println!("{resp}");
    Ok(())
}

fn foreground_id() -> isize {
    #[cfg(windows)]
    {
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize }
    }
    #[cfg(not(windows))]
    {
        uia::list_foreground_elements(1)
            .ok()
            .map(|s| s.hwnd)
            .unwrap_or(0)
    }
}

fn sandbox_test_editor() -> String {
    #[cfg(windows)]
    {
        "C:\\Windows\\system32\\notepad.exe".to_string()
    }
    #[cfg(not(windows))]
    {
        crate::sandbox::test_editor()
    }
}

fn sandbox_test_calc() -> String {
    #[cfg(windows)]
    {
        "C:\\Windows\\system32\\calc.exe".to_string()
    }
    #[cfg(not(windows))]
    {
        crate::sandbox::test_calc()
    }
}
