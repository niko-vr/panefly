//! Client of the daemon that owns the shared hidden desktop, and its on-demand start.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::CloseHandle;
#[cfg(windows)]
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, STARTUPINFOW,
};

use crate::ipc::{connect_door, door_dir, to_hex, MAX_LINE_BYTES};

pub struct Client {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Client {
    /// Connects to a running daemon; never starts one.
    pub fn connect() -> Result<Self> {
        let (stream, key) = connect_door(&door_dir())?;
        // A request can wait behind a launch from another client.
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let writer = stream.try_clone()?;
        let mut client = Client {
            writer,
            reader: BufReader::new(stream),
        };
        let auth = client.request(&json!({"key": to_hex(&key)}))?;
        if auth.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(anyhow!("daemon auth failed: {auth}"));
        }
        Ok(client)
    }

    pub fn connect_or_spawn() -> Result<Self> {
        if let Ok(c) = Self::connect() {
            return Ok(c);
        }
        spawn_daemon()?;
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut spawned = Instant::now();
        loop {
            // A daemon that was just exiting makes the new one quit; start another.
            if spawned.elapsed() >= Duration::from_secs(1) {
                spawn_daemon()?;
                spawned = Instant::now();
            }
            match Self::connect() {
                Ok(c) => return Ok(c),
                Err(e) if Instant::now() >= deadline => {
                    return Err(anyhow!("panefly daemon did not come up: {e}"))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    pub fn request(&mut self, payload: &Value) -> Result<Value> {
        let line = payload.to_string();
        if line.len() >= MAX_LINE_BYTES {
            return Err(anyhow!("request too large for the daemon (64 KB limit)"));
        }
        writeln!(self.writer, "{line}")?;
        self.writer.flush()?;
        let mut reply = String::new();
        if self.reader.read_line(&mut reply)? == 0 {
            return Err(anyhow!("daemon disconnected"));
        }
        Ok(serde_json::from_str(&reply)?)
    }
}

#[cfg(windows)]
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain([0]).collect()
}

/// Starts the daemon without a window and without inheriting any handle, so a caller whose
/// output is a pipe is not kept waiting by it.
fn spawn_daemon() -> Result<()> {
    let exe = std::env::current_exe()?;
    let home = crate::config::app_data_dir();
    std::fs::create_dir_all(&home)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        Command::new(&exe)
            .args(["daemon", "--idle-exit"])
            .current_dir(&home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| anyhow!("could not start the panefly daemon: {e}"))?;
        return Ok(());
    }
    #[cfg(windows)]
    {
    let exe_w = wide(exe.as_os_str());
    let home_w = wide(home.as_os_str());

    let start = |flags: PROCESS_CREATION_FLAGS| -> windows::core::Result<()> {
        let mut cmd = wide(std::ffi::OsStr::new(&format!(
            "{} daemon --idle-exit",
            crate::guard::quote(&exe.to_string_lossy())
        )));
        // On the user's desktop even when the caller runs on a hidden one: the stop keys
        // are read there.
        let mut desktop = wide(std::ffi::OsStr::new("WinSta0\\Default"));
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR(exe_w.as_ptr()),
                PWSTR(cmd.as_mut_ptr()),
                None,
                None,
                false,
                flags,
                None,
                PCWSTR(home_w.as_ptr()),
                &si,
                &mut pi,
            )?;
            let _ = CloseHandle(pi.hProcess);
            let _ = CloseHandle(pi.hThread);
        }
        Ok(())
    };
    // Leave the caller's job if it allows that, so the desktop outlives the caller.
    start(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| start(CREATE_NO_WINDOW))
        .map_err(|e| anyhow!("could not start the panefly daemon: {e}"))
    }
}
