//! What the desktop shortcut starts: the agent screen, with no console window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
#[cfg(windows)]
use windows::core::{w, PCWSTR};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, IsIconic, MessageBoxW, SetForegroundWindow,
    ShowWindowAsync, MB_ICONERROR, SW_RESTORE,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() {
    #[cfg(windows)]
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("PaneflySandboxViewer"), PCWSTR::null()) {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            return;
        }
    }
    if let Err(message) = open() {
        #[cfg(windows)]
        {
            let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Panefly"), MB_ICONERROR);
            }
        }
        #[cfg(not(windows))]
        {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

fn open() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(if cfg!(windows) { "panefly.exe" } else { "panefly" });
    let mut cmd = Command::new(&exe);
    cmd.args(["sandbox", "view"])
        .args(std::env::args_os().skip(1))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    #[cfg(windows)]
    unsafe {
        let _ = AllowSetForegroundWindow(child.id());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}
