use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};

pub fn split_command_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    for ch in line.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            (_, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub struct Link {
    pub target: String,
    pub args: Vec<String>,
    pub workdir: Option<String>,
}

pub fn read_link(path: &Path) -> Result<Link> {
    let raw = std::fs::read_to_string(path)?;
    if path.extension().and_then(|e| e.to_str()) == Some("desktop") {
        let mut exec = None;
        for line in raw.lines() {
            if let Some(v) = line.strip_prefix("Exec=") {
                exec = Some(v.to_string());
            }
        }
        let exec = exec.ok_or_else(|| anyhow!("desktop file has no Exec"))?;
        let mut parts = split_command_line(&exec.replace("%u", "").replace("%f", "").replace("%F", "").replace("%U", ""));
        if parts.is_empty() {
            return Err(anyhow!("empty Exec"));
        }
        let target = parts.remove(0);
        return Ok(Link {
            target,
            args: parts,
            workdir: None,
        });
    }
    Err(anyhow!("Unix shortcuts (.desktop) only; Windows .lnk is not used here"))
}

pub fn write_link(path: &Path, target: &Path, _icon: &Path, description: &str) -> Result<()> {
    let body = format!(
        "[Desktop Entry]\nType=Application\nName=Panefly\nComment={description}\nExec={} sandbox view\nTerminal=false\n",
        target.display()
    );
    std::fs::write(path, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(path)?.permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(path, p)?;
    }
    Ok(())
}

pub fn desktop_dir() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        let d = PathBuf::from(home).join("Desktop");
        if d.is_dir() {
            return Ok(d);
        }
        let d = PathBuf::from(std::env::var_os("HOME").unwrap()).join("desktop");
        if d.is_dir() {
            return Ok(d);
        }
    }
    Err(anyhow!("no Desktop folder found"))
}

pub fn associated_program(_path: &Path) -> Option<String> {
    None
}

pub fn on_users_desktop() -> bool {
    true
}

pub fn claim(name: &str) -> bool {
    let dir = crate::config::app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{name}.claim"));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .is_ok()
}

pub fn process_running(stem: &str) -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return false;
    };
    for e in rd.flatten() {
        let cmd = e.path().join("comm");
        if let Ok(name) = std::fs::read_to_string(cmd) {
            if name.trim() == stem {
                return true;
            }
        }
    }
    false
}

pub const ICON_SIZE: i32 = 32;

pub fn icon_image(_stopped: bool) -> Vec<u8> {
    Vec::new()
}

pub fn write_icon_file(_path: &Path) -> Result<()> {
    Ok(())
}

pub fn create_desktop_shortcut() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = desktop_dir()?;
    #[cfg(target_os = "macos")]
    {
        let path = dir.join("Panefly.command");
        std::fs::write(
            &path,
            format!("#!/bin/sh\nexec \"{}\" sandbox view\n", exe.display()),
        )?;
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(&path)?.permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&path, p)?;
        return Ok(path);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let path = dir.join("Panefly.desktop");
        write_link(&path, &exe, Path::new(""), "Agent screen")?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_split_like_windows_does() {
        assert_eq!(
            split_command_line(r#"-m "http server" --port 80"#),
            ["-m", "http server", "--port", "80"]
        );
        assert!(split_command_line("  ").is_empty());
    }
}
