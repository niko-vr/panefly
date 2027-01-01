//! Launch policy for the isolated display. Closest path to the Windows hidden-desktop guard.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};

pub const CONSOLE_COMMAND: &str = "__console";

#[derive(Debug)]
pub struct Prepared {
    pub command_line: String,
    pub cwd: Option<String>,
    pub agent_profile: bool,
}

const CHROMIUM: [&str; 8] = [
    "chrome",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "msedge",
    "brave",
    "brave-browser",
    "vivaldi",
];

pub fn agent_profile_root() -> PathBuf {
    crate::config::app_data_dir().join("browser-profiles")
}

pub fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"', '\'']) {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

fn which(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn installed_browser() -> Option<PathBuf> {
    for name in [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "microsoft-edge",
        "brave-browser",
        "firefox",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Firefox.app/Contents/MacOS/firefox",
    ] {
        if let Some(p) = which(name) {
            return Some(p);
        }
        let p = PathBuf::from(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn prepare(
    exe: &str,
    args: &[String],
    cwd: Option<&str>,
    profile_root: &Path,
    _console_window: bool,
    _by_user: bool,
) -> Result<Prepared> {
    let mut exe = exe.trim().to_string();
    let mut args = args.to_vec();
    if exe.is_empty() {
        return Err(anyhow!("nothing to launch"));
    }
    let lower = exe.to_ascii_lowercase();
    let mut agent_profile = false;
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let browser = installed_browser().ok_or_else(|| anyhow!("no browser found to open the link"))?;
        args.insert(0, exe);
        exe = browser.to_string_lossy().into_owned();
    }
    let stem = Path::new(&exe)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if CHROMIUM.iter().any(|c| stem.contains(c)) || stem.contains("firefox") {
        agent_profile = true;
        std::fs::create_dir_all(profile_root)?;
        let profile = profile_root.join("Default");
        std::fs::create_dir_all(&profile)?;
        if stem.contains("firefox") {
            args.push("-profile".into());
            args.push(profile.to_string_lossy().into_owned());
            args.push("-no-remote".into());
        } else {
            args.push(format!("--user-data-dir={}", profile.display()));
            args.push("--no-first-run".into());
            args.push("--no-default-browser-check".into());
        }
    }
    let mut command_line = quote(&exe);
    for a in &args {
        command_line.push(' ');
        command_line.push_str(&quote(a));
    }
    Ok(Prepared {
        command_line,
        cwd: cwd.map(|s| s.to_string()),
        agent_profile,
    })
}
