//! Windows shell helpers: shortcuts, file associations, command lines, the app icon.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HANDLE, HLOCAL,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::Shell::{
    AssocQueryStringW, CommandLineToArgvW, FOLDERID_Desktop, IShellLinkW, SHGetKnownFolderPath,
    ShellLink, ASSOCF_NONE, ASSOCSTR_EXECUTABLE, KF_FLAG_DEFAULT,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn text(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Splits arguments the way a program started with this command line would see them.
pub fn split_command_line(line: &str) -> Vec<String> {
    if line.trim().is_empty() {
        return Vec::new();
    }
    // The program name follows other quoting rules, so a dummy one goes first.
    let full = wide(&format!("x {line}"));
    let mut count = 0i32;
    unsafe {
        let argv = CommandLineToArgvW(PCWSTR(full.as_ptr()), &mut count);
        if argv.is_null() {
            return Vec::new();
        }
        let args = (1..count as usize)
            .filter_map(|i| (*argv.add(i)).to_string().ok())
            .collect();
        let _ = LocalFree(HLOCAL(argv as *mut _));
        args
    }
}

pub struct Link {
    pub target: String,
    pub args: Vec<String>,
    pub workdir: Option<String>,
}

pub fn read_link(path: &Path) -> Result<Link> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file = wide(&path.to_string_lossy());
        link.cast::<IPersistFile>()?
            .Load(PCWSTR(file.as_ptr()), STGM_READ)?;
        let mut buf = vec![0u16; 4096];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
        let target = text(&buf);
        if target.is_empty() {
            return Err(anyhow!(
                "this shortcut does not point to a program file (a Store app or a system folder)"
            ));
        }
        buf.fill(0);
        link.GetArguments(&mut buf)?;
        let args = split_command_line(&text(&buf));
        buf.fill(0);
        link.GetWorkingDirectory(&mut buf)?;
        let workdir = Some(text(&buf)).filter(|d| Path::new(d).is_dir());
        Ok(Link {
            target,
            args,
            workdir,
        })
    }
}

pub fn write_link(path: &Path, target: &Path, icon: &Path, description: &str) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let target_w = wide(&target.to_string_lossy());
        link.SetPath(PCWSTR(target_w.as_ptr()))?;
        let icon_w = wide(&icon.to_string_lossy());
        link.SetIconLocation(PCWSTR(icon_w.as_ptr()), 0)?;
        let description_w = wide(description);
        link.SetDescription(PCWSTR(description_w.as_ptr()))?;
        let file = wide(&path.to_string_lossy());
        link.cast::<IPersistFile>()?
            .Save(PCWSTR(file.as_ptr()), true)?;
        Ok(())
    }
}

pub fn desktop_dir() -> Result<PathBuf> {
    unsafe {
        let raw: PWSTR = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0 as *const _));
        Ok(PathBuf::from(path?))
    }
}

/// The desktop program registered for files like `path`.
pub fn associated_program(path: &Path) -> Option<String> {
    let ext = wide(&format!(".{}", path.extension()?.to_str()?));
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            PCWSTR(ext.as_ptr()),
            PCWSTR::null(),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()
        .ok()?;
    }
    Some(text(&buf)).filter(|p| Path::new(p).is_file())
}

/// Whether a process named `<stem>.exe` is running in any window station or desktop.
/// Whether this thread is on the user's screen rather than on a hidden desktop.
pub fn on_users_desktop() -> bool {
    let mut name = [0u16; 128];
    let read = unsafe {
        GetThreadDesktop(GetCurrentThreadId()).and_then(|desktop| {
            GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_NAME,
                Some(name.as_mut_ptr().cast()),
                std::mem::size_of_val(&name) as u32,
                None,
            )
        })
    };
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    read.is_ok() && String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("Default")
}

/// Takes a named mutex for the rest of the process; `false` when another process holds it.
pub fn claim(name: &str) -> bool {
    let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        match CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
            // The handle stays open until exit.
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => false,
        }
    }
}

pub fn process_running(stem: &str) -> bool {
    let wanted = format!("{stem}.exe");
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return true;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more && !found {
            found = text(&entry.szExeFile).eq_ignore_ascii_case(&wanted);
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

pub const ICON_SIZE: i32 = 32;

/// A screen with a status dot, as an icon resource: header, BGRA rows bottom up, empty mask.
pub fn icon_image(stopped: bool) -> Vec<u8> {
    let size = ICON_SIZE;
    let dot: [u8; 4] = if stopped {
        [0x47, 0x47, 0xE5, 255]
    } else {
        [0x59, 0xC7, 0x3F, 255]
    };
    let pixel = |x: i32, y: i32| -> [u8; 4] {
        if (x - 23).pow(2) + (y - 22).pow(2) <= 49 {
            dot
        } else if (2..30).contains(&x) && (4..24).contains(&y) {
            if (4..28).contains(&x) && (6..22).contains(&y) {
                [0x22, 0x1B, 0x16, 255]
            } else {
                [0xF0, 0xEA, 0xE6, 255]
            }
        } else if ((13..19).contains(&x) && (24..28).contains(&y))
            || ((8..24).contains(&x) && (27..30).contains(&y))
        {
            [0xF0, 0xEA, 0xE6, 255]
        } else {
            [0, 0, 0, 0]
        }
    };
    let mut out = Vec::new();
    for v in [40u32, size as u32, size as u32 * 2] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    for y in (0..size).rev() {
        for x in 0..size {
            out.extend_from_slice(&pixel(x, y));
        }
    }
    out.resize(out.len() + (size * 4) as usize, 0);
    out
}

pub fn write_icon_file(path: &Path) -> Result<()> {
    let image = icon_image(false);
    let size = ICON_SIZE as u8;
    let mut out = vec![0, 0, 1, 0, 1, 0, size, size, 0, 0, 1, 0, 32, 0];
    out.extend_from_slice(&(image.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(&image);
    std::fs::write(path, out)?;
    Ok(())
}

/// Puts "Panefly" on the user's desktop; it opens the agent screen without a console window.
pub fn create_desktop_shortcut() -> Result<PathBuf> {
    let launcher = std::env::current_exe()?.with_file_name("paneflyw.exe");
    if !launcher.is_file() {
        return Err(anyhow!("{} not found", launcher.display()));
    }
    let dir = crate::config::app_data_dir();
    std::fs::create_dir_all(&dir)?;
    let icon = dir.join("panefly.ico");
    write_icon_file(&icon)?;
    let link = desktop_dir()?.join("Panefly.lnk");
    write_link(&link, &launcher, &icon, "Agent screen")?;
    Ok(link)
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

    #[test]
    fn shortcut_round_trip() {
        let dir = std::env::temp_dir().join(format!("panefly-lnk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("n.lnk");
        let target = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("notepad.exe");
        let icon = dir.join("n.ico");
        write_icon_file(&icon).unwrap();
        write_link(&link, &target, &icon, "test").unwrap();
        assert!(read_link(&link)
            .unwrap()
            .target
            .eq_ignore_ascii_case(&target.to_string_lossy()));
    }
}
