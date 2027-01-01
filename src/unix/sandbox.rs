//! Isolated agent display. Linux uses Xvfb when present (closest to CreateDesktopW).
//! Mac has no nested desktop; programs run in the user session and that limit is reported.

use anyhow::{anyhow, Result};
use serde::Serialize;
use std::cell::Cell;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::capture::{capture_display, RawFrame};
use crate::job::{desktop_job_name, Job};
use crate::safety::is_sensitive_window;
use crate::uia::{UiElement, WindowSnapshot};

#[derive(Debug, Clone, Serialize)]
pub struct SandboxWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
    pub sensitive: bool,
    pub focused: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SandboxStatus {
    pub active: bool,
    pub desktop_name: String,
    pub width: u32,
    pub height: u32,
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub focused_hwnd: Option<isize>,
    pub focused_child: Option<isize>,
    pub launched_pids: Vec<u32>,
    pub window_count: usize,
    pub process_count: usize,
    pub internal_clipboard_len: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SandboxLaunchResult {
    pub pid: u32,
    pub desktop_path: String,
    pub hwnd: Option<isize>,
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub struct Sandbox {
    desktop_name: String,
    width: u32,
    height: u32,
    display: Option<String>,
    xvfb: Mutex<Option<Child>>,
    job: Arc<Job>,
    exec_jobs: Vec<Job>,
    launched: Mutex<Vec<u32>>,
    cursor: Mutex<(i32, i32)>,
    clipboard: Mutex<String>,
    by_user: Cell<bool>,
    isolation_note: Option<String>,
}

fn check_desktop_name(name: &str) -> Result<()> {
    if name.eq_ignore_ascii_case("default")
        || name.eq_ignore_ascii_case("winlogon")
        || name.contains('\\')
        || name.contains('/')
        || name.contains(' ')
        || name.is_empty()
    {
        return Err(anyhow!("refused desktop name {name}"));
    }
    Ok(())
}

fn pick_display() -> String {
    for n in 90..120 {
        let sock = format!("/tmp/.X11-unix/X{n}");
        if !std::path::Path::new(&sock).exists() {
            return format!(":{n}");
        }
    }
    ":90".into()
}

fn start_xvfb(display: &str, width: u32, height: u32) -> Result<Child> {
    let child = Command::new("Xvfb")
        .args([
            display,
            "-screen",
            "0",
            &format!("{width}x{height}x24"),
            "-nolisten",
            "tcp",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| anyhow!("Xvfb is required for an isolated Linux desktop: {e}"))?;
    for _ in 0..40 {
        if std::path::Path::new(&format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .exists()
        {
            return Ok(child);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(child)
}

pub fn display_for(desktop: &str) -> Option<String> {
    let path = crate::config::app_data_dir().join(format!("{desktop}.display"));
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn test_editor() -> String {
    for c in ["gedit", "mousepad", "xed", "kate", "leafpad", "nano", "xterm"] {
        if which(c) {
            return c.into();
        }
    }
    "xterm".into()
}

pub fn test_calc() -> String {
    for c in ["gnome-calculator", "kcalc", "galculator", "xcalc"] {
        if which(c) {
            return c.into();
        }
    }
    "xcalc".into()
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

impl Sandbox {
    pub fn start(name: &str, width: u32, height: u32) -> Result<Self> {
        let name = if name.trim().is_empty() {
            "PaneflyAgent".to_string()
        } else {
            name.trim().to_string()
        };
        check_desktop_name(&name)?;
        let w = width.clamp(640, 3840);
        let h = height.clamp(480, 2160);
        let (job, _) = Job::create(&desktop_job_name(&name))?;
        let mut display = None;
        let mut xvfb = None;
        let mut isolation_note = None;
        #[cfg(target_os = "linux")]
        {
            if which("Xvfb") {
                let d = pick_display();
                xvfb = Some(start_xvfb(&d, w, h)?);
                display = Some(d.clone());
                let _ = std::fs::create_dir_all(crate::config::app_data_dir());
                let _ = std::fs::write(
                    crate::config::app_data_dir().join(format!("{name}.display")),
                    &d,
                );
            } else {
                isolation_note = Some(
                    "Xvfb is not installed; programs open on the current DISPLAY".into(),
                );
                display = std::env::var("DISPLAY").ok();
            }
        }
        #[cfg(target_os = "macos")]
        {
            isolation_note = Some(
                "macOS has no CreateDesktopW/Xvfb equivalent; launches share the user session"
                    .into(),
            );
        }
        Ok(Self {
            desktop_name: name,
            width: w,
            height: h,
            display,
            xvfb: Mutex::new(xvfb),
            job: Arc::new(job),
            exec_jobs: Vec::new(),
            launched: Mutex::new(Vec::new()),
            cursor: Mutex::new((40, 40)),
            clipboard: Mutex::new(String::new()),
            by_user: Cell::new(false),
            isolation_note,
        })
    }

    pub fn desktop_name(&self) -> &str {
        &self.desktop_name
    }

    pub fn acting<T>(&self, by_user: bool, f: impl FnOnce(&Self) -> T) -> T {
        self.by_user.set(by_user);
        let result = f(self);
        self.by_user.set(false);
        result
    }

    pub fn status(&self) -> Result<SandboxStatus> {
        let wins = self.list_windows().unwrap_or_default();
        let (cx, cy) = *self.cursor.lock().unwrap();
        Ok(SandboxStatus {
            active: true,
            desktop_name: self.desktop_name.clone(),
            width: self.width,
            height: self.height,
            cursor_x: cx,
            cursor_y: cy,
            focused_hwnd: wins.last().map(|w| w.hwnd),
            focused_child: None,
            launched_pids: self.launched.lock().unwrap().clone(),
            window_count: wins.len(),
            process_count: self.process_count(),
            internal_clipboard_len: self.clipboard.lock().unwrap().len(),
        })
    }

    pub fn process_count(&self) -> usize {
        self.job.pids().len() + self.exec_jobs.iter().map(|j| j.pids().len()).sum::<usize>()
    }

    pub fn adopt(&mut self, job: Job) {
        self.exec_jobs.retain(|j| !j.pids().is_empty());
        self.exec_jobs.push(job);
    }

    pub fn list_windows(&self) -> Result<Vec<SandboxWindow>> {
        let _guard = DisplayGuard::enter(self.display.as_deref());
        let snap_hwnds = crate::uia::list_foreground_elements(80)
            .ok()
            .map(|s| s.hwnd);
        #[cfg(target_os = "linux")]
        {
            let x = crate::x11::X11::connect(self.display.as_deref())?;
            let raw = crate::x11::list_windows(&x)?;
            return Ok(raw
                .into_iter()
                .enumerate()
                .map(|(i, (id, title, class, l, t, w, h))| SandboxWindow {
                    hwnd: id as isize,
                    pid: 0,
                    title: title.clone(),
                    class_name: class.clone(),
                    left: l as i32,
                    top: t as i32,
                    right: l as i32 + w as i32,
                    bottom: t as i32 + h as i32,
                    width: w as i32,
                    height: h as i32,
                    sensitive: is_sensitive_window(&title, &class).is_some(),
                    focused: snap_hwnds == Some(id as isize) || i + 1 == 1,
                })
                .collect());
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = snap_hwnds;
            Ok(Vec::new())
        }
    }

    pub fn launch(
        &self,
        exe: String,
        args: Vec<String>,
        cwd: Option<String>,
        wait_window_ms: u64,
    ) -> Result<SandboxLaunchResult> {
        let prepared = crate::guard::prepare(
            &exe,
            &args,
            cwd.as_deref(),
            &crate::guard::agent_profile_root(),
            true,
            self.by_user.get(),
        )?;
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(&prepared.command_line);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(d) = &self.display {
            cmd.env("DISPLAY", d);
        }
        if let Some(c) = prepared.cwd.or(cwd) {
            cmd.current_dir(c);
        }
        let child = cmd.spawn()?;
        let pid = child.id();
        self.job.assign_pid(pid)?;
        self.launched.lock().unwrap().push(pid);
        std::thread::sleep(Duration::from_millis(wait_window_ms.min(3000)));
        let wins = self.list_windows().unwrap_or_default();
        let win = wins.last();
        Ok(SandboxLaunchResult {
            pid,
            desktop_path: self
                .display
                .clone()
                .unwrap_or_else(|| self.desktop_name.clone()),
            hwnd: win.map(|w| w.hwnd),
            title: win.map(|w| w.title.clone()),
            note: self.isolation_note.clone(),
        })
    }

    pub fn capture(&self) -> Result<RawFrame> {
        capture_display(self.display.as_deref(), 0)
    }

    pub fn move_cursor(&self, x: i32, y: i32) -> Result<(i32, i32)> {
        *self.cursor.lock().unwrap() = (x, y);
        let _guard = DisplayGuard::enter(self.display.as_deref());
        let _ = crate::input::move_cursor(x, y);
        Ok((x, y))
    }

    pub fn guide_circle(&self, _x: i32, _y: i32, _radius: i32) -> Result<()> {
        Ok(())
    }

    pub fn click_xy(&self, x: i32, y: i32, button: &str, clicks: u32) -> Result<SandboxWindow> {
        self.move_cursor(x, y)?;
        let _guard = DisplayGuard::enter(self.display.as_deref());
        crate::input::click_xy(x, y, button, clicks, false)?;
        let wins = self.list_windows()?;
        wins.into_iter()
            .find(|w| x >= w.left && x < w.right && y >= w.top && y < w.bottom)
            .or_else(|| self.list_windows().ok()?.into_iter().next())
            .ok_or_else(|| anyhow!("no window at click"))
    }

    pub fn type_text(&self, text: &str, hwnd: Option<isize>) -> Result<(isize, usize)> {
        let _guard = DisplayGuard::enter(self.display.as_deref());
        crate::input::type_unicode(text)?;
        self.clipboard.lock().unwrap().push_str(text);
        Ok((hwnd.unwrap_or(0), text.chars().count()))
    }

    pub fn hotkey(&self, combo: &str, _hwnd: Option<isize>) -> Result<String> {
        let _guard = DisplayGuard::enter(self.display.as_deref());
        crate::input::hotkey(combo)?;
        Ok(combo.to_string())
    }

    pub fn scroll(&self, delta_lines: i32, x: Option<i32>, y: Option<i32>) -> Result<isize> {
        if let (Some(x), Some(y)) = (x, y) {
            self.move_cursor(x, y)?;
        }
        let _guard = DisplayGuard::enter(self.display.as_deref());
        crate::input::scroll(delta_lines)?;
        Ok(0)
    }

    pub fn read_text(&self, hwnd: Option<isize>) -> Result<(isize, String)> {
        Ok((hwnd.unwrap_or(0), self.clipboard.lock().unwrap().clone()))
    }

    pub fn elements(&self, hwnd: Option<isize>, max_items: usize) -> Result<(WindowSnapshot, String)> {
        let _guard = DisplayGuard::enter(self.display.as_deref());
        let snap = match hwnd {
            Some(h) => crate::uia::list_elements_for_hwnd(h, max_items)?,
            None => crate::uia::list_foreground_elements(max_items)?,
        };
        Ok((snap, "window-list".into()))
    }

    pub fn press_element(
        &self,
        hwnd: Option<isize>,
        id: Option<usize>,
        name: Option<String>,
    ) -> Result<(UiElement, String)> {
        let _guard = DisplayGuard::enter(self.display.as_deref());
        let target = hwnd.unwrap_or(0);
        let el = if let Some(id) = id {
            crate::uia::invoke_element_by_id(target, id, 80)?
        } else if let Some(name) = name {
            crate::uia::invoke_element_by_name(target, &name, 80)?
        } else {
            return Err(anyhow!("press needs --id or a name"));
        };
        Ok((el, "window-list".into()))
    }

    pub fn set_value(&self, hwnd: Option<isize>, id: usize, text: &str) -> Result<(UiElement, String)> {
        let _guard = DisplayGuard::enter(self.display.as_deref());
        let el = crate::uia::set_element_value(hwnd.unwrap_or(0), id, text, 80)?;
        Ok((el, "window-list".into()))
    }

    pub fn move_window(&self, _hwnd: isize, _x: i32, _y: i32) -> Result<()> {
        Ok(())
    }

    pub fn set_window_bounds(
        &self,
        _hwnd: isize,
        _x: i32,
        _y: i32,
        _width: i32,
        _height: i32,
    ) -> Result<()> {
        Ok(())
    }

    pub fn stop(mut self) -> Vec<u32> {
        let mut pids = self.job.terminate();
        for job in self.exec_jobs.drain(..) {
            pids.extend(job.terminate());
        }
        if let Some(mut child) = self.xvfb.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(
            crate::config::app_data_dir().join(format!("{}.display", self.desktop_name)),
        );
        pids
    }
}

struct DisplayGuard {
    prev: Option<String>,
    changed: bool,
}

impl DisplayGuard {
    fn enter(display: Option<&str>) -> Self {
        let prev = std::env::var("DISPLAY").ok();
        if let Some(d) = display {
            std::env::set_var("DISPLAY", d);
            Self {
                prev,
                changed: true,
            }
        } else {
            Self {
                prev,
                changed: false,
            }
        }
    }
}

impl Drop for DisplayGuard {
    fn drop(&mut self) {
        if self.changed {
            match &self.prev {
                Some(v) => std::env::set_var("DISPLAY", v),
                None => std::env::remove_var("DISPLAY"),
            }
        }
    }
}

#[cfg(test)]
mod name_tests {
    use super::check_desktop_name;

    #[test]
    fn only_panefly_desktops_may_be_used() {
        for name in ["Default", "default", "Winlogon", "Panefly\\x", "Panefly x"] {
            assert!(check_desktop_name(name).is_err(), "{name} must be refused");
        }
        assert!(check_desktop_name("PaneflyAgent").is_ok());
    }
}
