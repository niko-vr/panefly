//! `panefly sandbox exec`: run a command on the shared hidden desktop from a shell, with the
//! caller's input, output and exit code.

use anyhow::{anyhow, Result};
use base64::Engine;
use serde_json::json;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
};
use windows::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, SetConsoleTitleW, CONSOLE_MODE, STD_ERROR_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, ResumeThread, TerminateProcess, WaitForSingleObject,
    CREATE_NO_WINDOW, CREATE_SUSPENDED, INFINITE, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOW,
};

use crate::client::Client;
use crate::host::DEFAULT_DESKTOP;
use crate::job::{Job, EXEC_JOB_PREFIX};
use crate::safety::KillSwitch;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Runs an encoded command line in the console this process was started in, exactly as written.
pub fn console(encoded: &str) -> Result<i32> {
    let line = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(encoded)?)?;
    let mut cmd_w = wide(&line);
    let title = wide(&line);
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let mut code = 1u32;
    unsafe {
        let _ = SetConsoleTitleW(PCWSTR(title.as_ptr()));
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_w.as_mut_ptr()),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .map_err(|e| anyhow!("could not run '{line}': {e}"))?;
        let _ = CloseHandle(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let _ = GetExitCodeProcess(pi.hProcess, &mut code);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(code as i32)
}

/// Returns the exit code of the command.
pub fn run(command: &[String]) -> Result<i32> {
    let (exe, args) = command
        .split_first()
        .ok_or_else(|| anyhow!("usage: panefly sandbox exec -- <program> [args...]"))?;

    let ks = KillSwitch::new();
    if ks.is_stopped() {
        return Err(anyhow!(ks.refusal()));
    }
    let mut daemon = Client::connect_or_spawn()?;
    let started = daemon.request(&json!({"t": "sandbox_start"}))?;
    if started.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return Err(anyhow!("hidden desktop did not start: {started}"));
    }
    let desktop = started["status"]["desktop_name"]
        .as_str()
        .unwrap_or(DEFAULT_DESKTOP)
        .to_string();

    let prepared = crate::guard::prepare(
        exe,
        args,
        None,
        &crate::guard::agent_profile_root(),
        false,
        false,
    )?;
    let mut cmd_w = wide(&prepared.command_line);
    let mut desktop_w = wide(&format!("WinSta0\\{desktop}"));

    let std_handle = |id| {
        let h = unsafe { GetStdHandle(id) }.unwrap_or_default();
        if !h.is_invalid() && h != HANDLE::default() && h != INVALID_HANDLE_VALUE {
            let _ = unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) };
        }
        h
    };
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop_w.as_mut_ptr()),
        dwFlags: STARTF_USESTDHANDLES,
        hStdInput: std_handle(STD_INPUT_HANDLE),
        hStdOutput: std_handle(STD_OUTPUT_HANDLE),
        hStdError: std_handle(STD_ERROR_HANDLE),
        ..Default::default()
    };
    // Console handles only work for a child that shares the console. With pipes, the child
    // gets a hidden console of its own, so nothing can put a terminal on the user's screen.
    let mut mode = CONSOLE_MODE::default();
    let in_terminal = unsafe { GetConsoleMode(si.hStdOutput, &mut mode) }.is_ok();
    let flags = if in_terminal {
        CREATE_SUSPENDED
    } else {
        CREATE_SUSPENDED | CREATE_NO_WINDOW
    };

    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_w.as_mut_ptr()),
            None,
            None,
            true,
            PROCESS_CREATION_FLAGS(flags.0),
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    }
    .map_err(|e| anyhow!("could not run '{exe}' on the hidden desktop: {e}"))?;

    // A job of its own, which the daemon holds too: `sandbox stop` then ends this command and
    // everything it started, even when this shell already runs inside another job.
    let name = format!("{EXEC_JOB_PREFIX}{}-{}", std::process::id(), pi.dwProcessId);
    let job = Job::create(&name).and_then(|(job, _)| {
        job.assign(pi.hProcess)?;
        let reply = daemon.request(&json!({"t": "sandbox_adopt", "job": name}))?;
        if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(anyhow!("the daemon did not take the job: {reply}"));
        }
        Ok(job)
    });
    // Holding no connection while the command runs lets the daemon count itself idle.
    drop(daemon);
    let job = match job {
        Ok(job) => job,
        Err(e) => {
            unsafe {
                let _ = TerminateProcess(pi.hProcess, 1);
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
            }
            return Err(anyhow!("'{exe}' was not run: {e}"));
        }
    };
    let mut code = 1u32;
    unsafe {
        ResumeThread(pi.hThread);
        let _ = CloseHandle(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let _ = GetExitCodeProcess(pi.hProcess, &mut code);
        let _ = CloseHandle(pi.hProcess);
    }
    drop(job);
    Ok(code as i32)
}
