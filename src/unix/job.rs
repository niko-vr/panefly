//! Unix stand-in for a Windows job object: a named list of PIDs that `stop` can signal.

use anyhow::{anyhow, Result};
use std::time::{Duration, Instant};

pub struct Job {
    name: String,
    pids: std::sync::Mutex<Vec<u32>>,
}

pub const EXEC_JOB_PREFIX: &str = "panefly-exec-";

pub fn desktop_job_name(desktop: &str) -> String {
    format!("panefly-job-{desktop}")
}

fn job_dir() -> std::path::PathBuf {
    crate::config::app_data_dir().join("jobs")
}

fn job_path(name: &str) -> std::path::PathBuf {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    job_dir().join(safe)
}

fn pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists() || kill(pid as i32, 0) == 0
}

fn kill(pid: i32, sig: i32) -> i32 {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(pid, sig) }
}

fn read_pids(name: &str) -> Vec<u32> {
    let raw = std::fs::read_to_string(job_path(name)).unwrap_or_default();
    raw.lines()
        .filter_map(|l| l.trim().parse().ok())
        .filter(|pid| pid_alive(*pid))
        .collect()
}

fn write_pids(name: &str, pids: &[u32]) {
    let _ = std::fs::create_dir_all(job_dir());
    let body = pids
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = std::fs::write(job_path(name), body);
}

impl Job {
    pub fn create(name: &str) -> Result<(Self, bool)> {
        let _ = std::fs::create_dir_all(job_dir());
        let owner = !job_path(name).exists();
        if owner {
            write_pids(name, &[]);
        }
        Ok((
            Self {
                name: name.to_string(),
                pids: std::sync::Mutex::new(read_pids(name)),
            },
            owner,
        ))
    }

    pub fn open(name: &str) -> Result<Self> {
        if !job_path(name).exists() {
            return Err(anyhow!("job {name} is not running"));
        }
        Ok(Self {
            name: name.to_string(),
            pids: std::sync::Mutex::new(read_pids(name)),
        })
    }

    pub fn assign_pid(&self, pid: u32) -> Result<()> {
        let mut g = self.pids.lock().unwrap();
        if !g.contains(&pid) {
            g.push(pid);
        }
        write_pids(&self.name, &g);
        Ok(())
    }

    pub fn pids(&self) -> Vec<u32> {
        let live = read_pids(&self.name);
        *self.pids.lock().unwrap() = live.clone();
        live
    }

    pub fn terminate(&self) -> Vec<u32> {
        let pids = self.pids();
        for pid in &pids {
            let _ = kill(*pid as i32, 15);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && self.pids().iter().any(|p| pid_alive(*p)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        for pid in self.pids() {
            let _ = kill(pid as i32, 9);
        }
        let _ = std::fs::remove_file(job_path(&self.name));
        pids
    }
}
