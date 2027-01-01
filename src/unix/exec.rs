use anyhow::{anyhow, Result};
use base64::Engine;
use serde_json::json;
use std::process::{Command, Stdio};

use crate::client::Client;
use crate::host::DEFAULT_DESKTOP;
use crate::job::{Job, EXEC_JOB_PREFIX};
use crate::safety::KillSwitch;

pub fn console(encoded: &str) -> Result<i32> {
    let line = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(encoded)?)?;
    let status = Command::new("sh").args(["-c", &line]).status()?;
    Ok(status.code().unwrap_or(1))
}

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
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(&prepared.command_line);
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(display) = crate::sandbox::display_for(&desktop) {
        cmd.env("DISPLAY", display);
    }
    if let Some(cwd) = prepared.cwd {
        cmd.current_dir(cwd);
    }
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let name = format!("{EXEC_JOB_PREFIX}{}-{}", std::process::id(), pid);
    let (job, _) = Job::create(&name)?;
    job.assign_pid(pid)?;
    let reply = daemon.request(&json!({"t": "sandbox_adopt", "job": name}))?;
    if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let _ = child.kill();
        return Err(anyhow!("the daemon did not take the job: {reply}"));
    }
    drop(daemon);
    let status = child.wait()?;
    drop(job);
    Ok(status.code().unwrap_or(1))
}
