//! Tray icon of the daemon: tells the user an agent started working on the hidden desktop and
//! opens the viewer when they click. It never opens a window by itself.

use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW, FindWindowW, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, IsIconic, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindowAsync, TrackPopupMenu,
    GWLP_USERDATA, HICON, LR_DEFAULTCOLOR, MF_STRING, MSG, SW_RESTORE, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_APP, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};

use crate::i18n::Lang;
use crate::safety::KillSwitch;

const WM_TRAY: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
const OPEN: usize = 1;
const STOP: usize = 2;
const CLOSE_ALL: usize = 3;

static TRAY_WINDOW: AtomicIsize = AtomicIsize::new(0);

pub struct Hooks {
    /// Whether anything runs on the hidden desktop.
    pub busy: Box<dyn Fn() -> Option<bool> + Send>,
    /// Ends everything on the hidden desktop.
    pub close_all: Box<dyn Fn() + Send>,
}

struct Tray {
    hooks: Hooks,
    ks: KillSwitch,
    lang: Lang,
    taskbar_created: u32,
    busy: bool,
    stopped: bool,
    /// Normal and stopped.
    icons: [HICON; 2],
}

pub fn spawn(hooks: Hooks) {
    std::thread::spawn(move || {
        if let Err(e) = run(hooks) {
            eprintln!("tray: {e}");
        }
    });
}

/// Called before the process exits, so that no dead icon stays behind.
pub fn remove() {
    let raw = TRAY_WINDOW.swap(0, Ordering::SeqCst);
    if raw != 0 {
        let data = base_data(HWND(raw as *mut _));
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
    }
}

/// Brings an open viewer on the current desktop to the front.
pub fn focus_viewer() -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(w!("PaneflySandboxViewer"), PCWSTR::null()) else {
            return false;
        };
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        true
    }
}

fn open_viewer() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if focus_viewer() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    match std::process::Command::new(exe)
        .args(["sandbox", "view"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(child) => unsafe {
            let _ = AllowSetForegroundWindow(child.id());
        },
        Err(e) => eprintln!("tray: viewer did not start: {e}"),
    }
}

fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn copy_into(dst: &mut [u16], text: &str) {
    let mut units: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    units.resize(dst.len(), 0);
    dst.copy_from_slice(&units);
}

fn icon(stopped: bool) -> HICON {
    let image = crate::shell::icon_image(stopped);
    let size = crate::shell::ICON_SIZE;
    unsafe { CreateIconFromResourceEx(&image, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR) }
        .unwrap_or_default()
}

impl Tray {
    /// Adds or updates the icon; `balloon` also shows a silent notification.
    fn show(&self, hwnd: HWND, add: bool, balloon: bool) -> bool {
        let mut data = base_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = self.icons[usize::from(self.stopped)];
        copy_into(&mut data.szTip, self.lang.tray_tip(self.stopped));
        if balloon {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
            copy_into(&mut data.szInfoTitle, "Panefly");
            copy_into(&mut data.szInfo, self.lang.tray_started());
        }
        let action = if add { NIM_ADD } else { NIM_MODIFY };
        unsafe { Shell_NotifyIconW(action, &data) }.as_bool()
    }

    fn tick(&mut self, hwnd: HWND) {
        let stopped = self.ks.is_stopped();
        let busy = (self.hooks.busy)().unwrap_or(self.busy);
        // The user needs no notice about what they are watching.
        let started = busy
            && !self.busy
            && unsafe { FindWindowW(w!("PaneflySandboxViewer"), PCWSTR::null()).is_err() };
        self.busy = busy;
        self.stopped = stopped;
        // Updating also notices a lost icon: Explorer may restart while the menu is open.
        if !self.show(hwnd, false, started) {
            self.show(hwnd, true, false);
        }
    }

    fn menu(&mut self, hwnd: HWND) {
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        let stopped = self.ks.is_stopped();
        let items = [
            (OPEN, wide(self.lang.tray_open())),
            (STOP, wide(self.lang.stop_agents(stopped))),
            (CLOSE_ALL, wide(self.lang.tray_close_all())),
        ];
        let choice = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for (id, label) in &items {
                let _ = AppendMenuW(menu, MF_STRING, *id, PCWSTR(label.as_ptr()));
            }
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            // Without this the menu stays open after a click elsewhere.
            let _ = SetForegroundWindow(hwnd);
            let choice = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
                at.x,
                at.y,
                0,
                hwnd,
                None,
            );
            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            choice.0 as usize
        };
        match choice {
            OPEN => open_viewer(),
            STOP if stopped => self.ks.resume(),
            STOP => self.ks.trigger("tray menu"),
            CLOSE_ALL => (self.hooks.close_all)(),
            _ => {}
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Tray;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    match msg {
        WM_TRAY => {
            let event = lparam.0 as u32;
            if event == WM_LBUTTONUP || event == NIN_BALLOONUSERCLICK {
                open_viewer();
            } else if event == WM_RBUTTONUP {
                // The menu runs its own message loop; timer ticks in it are skipped below.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                (*ptr).menu(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            (*ptr).tick(hwnd);
            LRESULT(0)
        }
        m if m == (*ptr).taskbar_created => {
            (*ptr).show(hwnd, true, false);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run(hooks: Hooks) -> windows::core::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("PaneflyTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        // Hidden but top-level, so that it hears the taskbar being recreated.
        let hwnd = CreateWindowExW(
            Default::default(),
            class,
            w!("Panefly"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            instance,
            None,
        )?;
        let mut tray = Box::new(Tray {
            hooks,
            ks: KillSwitch::new(),
            lang: Lang::detect(None),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            busy: false,
            stopped: false,
            icons: [icon(false), icon(true)],
        });
        tray.stopped = tray.ks.is_stopped();
        TRAY_WINDOW.store(hwnd.0 as isize, Ordering::SeqCst);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *tray as *mut Tray as isize);
        eprintln!("tray icon added: {}", tray.show(hwnd, true, false));
        SetTimer(hwnd, 1, 1000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
