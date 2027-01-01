use anyhow::{anyhow, Result};
use serde::Serialize;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::GUID;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsA,
    SetupDiGetDeviceInterfaceDetailA, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_A,
};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, LPARAM, RECT, WAIT_TIMEOUT,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileA, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_WRITE_THROUGH, OPEN_EXISTING,
};
use windows::Win32::System::Threading::CreateEventA;
use windows::Win32::System::IO::{DeviceIoControl, GetOverlappedResultEx, OVERLAPPED};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};

// Parsec VDD IOCTL constants (ported from tools/windowspc-mcp/src/windowspc_mcp/display/driver.py)
pub const VDD_IOCTL_ADD: u32 = 0x0022E004;
pub const VDD_IOCTL_REMOVE: u32 = 0x0022A008;
pub const VDD_IOCTL_UPDATE: u32 = 0x0022A00C;
pub const VDD_IOCTL_VERSION: u32 = 0x0022E010;
const VDD_IOCTL_BUFFER_SIZE: usize = 32;

// {00b41627-04c4-429e-a26e-0265cf50c8fa}
pub const VDD_ADAPTER_GUID: GUID = GUID::from_values(
    0x00B41627,
    0x04C4,
    0x429E,
    [0xA2, 0x6E, 0x02, 0x65, 0xCF, 0x50, 0xC8, 0xFA],
);

#[derive(Debug, Clone, Serialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub device_name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub scale_pct: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct VddStatus {
    pub present: bool,
    pub version: Option<u32>,
    pub device_path: Option<String>,
    pub error: Option<String>,
}

/// Enable Per-Monitor DPI Awareness v2 so coordinates match physical pixels across mixed-DPI displays.
pub fn init_dpi_v2() -> bool {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

pub fn system_dpi() -> u32 {
    unsafe { GetDpiForSystem() }
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<MonitorInfo>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info.monitorInfo).as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let name_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let device_name = String::from_utf16_lossy(&info.szDevice[..name_len]);
            let mut dx = 96u32;
            let mut dy = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            out.push(MonitorInfo {
                index: out.len(),
                device_name,
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                width: r.right - r.left,
                height: r.bottom - r.top,
                primary: (info.monitorInfo.dwFlags & 1) != 0,
                dpi_x: dx,
                dpi_y: dy,
                scale_pct: (dx * 100) / 96,
            });
        }
        BOOL(1)
    }

    let mut monitors = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(cb),
            LPARAM(&mut monitors as *mut _ as isize),
        );
    }
    monitors
}

fn find_vdd_device_path() -> Result<Vec<u8>> {
    unsafe {
        let dev_info = SetupDiGetClassDevsA(
            Some(&VDD_ADAPTER_GUID),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )?;
        if dev_info.0 == INVALID_HANDLE_VALUE.0 as isize {
            return Err(anyhow!("Parsec VDD device info set not available"));
        }

        let result = (|| -> Result<Vec<u8>> {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            SetupDiEnumDeviceInterfaces(dev_info, None, &VDD_ADAPTER_GUID, 0, &mut iface)
                .map_err(|e| anyhow!("Parsec VDD interface not found: {e}"))?;

            // Allocate a large buffer for SP_DEVICE_INTERFACE_DETAIL_DATA_A
            let mut detail_buf = vec![0u8; 512];
            let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_A;
            (*detail_ptr).cbSize = if std::mem::size_of::<usize>() == 8 {
                8
            } else {
                5
            };

            let mut required = 0u32;
            SetupDiGetDeviceInterfaceDetailA(
                dev_info,
                &iface,
                Some(detail_ptr),
                detail_buf.len() as u32,
                Some(&mut required),
                None,
            )
            .map_err(|e| anyhow!("SetupDiGetDeviceInterfaceDetailA failed: {e}"))?;

            let path_start = std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_A, DevicePath);
            let tail = &detail_buf[path_start..];
            let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
            if nul == 0 {
                return Err(anyhow!("Empty Parsec VDD device path"));
            }
            let mut path = tail[..nul].to_vec();
            path.push(0);
            Ok(path)
        })();

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        result
    }
}

fn open_vdd_handle(path_nul: &[u8]) -> Result<HANDLE> {
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    unsafe {
        let handle = CreateFileA(
            windows::core::PCSTR(path_nul.as_ptr()),
            GENERIC_READ | GENERIC_WRITE,
            windows::Win32::Storage::FileSystem::FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL
                | FILE_FLAG_NO_BUFFERING
                | FILE_FLAG_OVERLAPPED
                | FILE_FLAG_WRITE_THROUGH,
            None,
        )?;
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            return Err(anyhow!(
                "CreateFileA returned invalid handle for Parsec VDD"
            ));
        }
        Ok(handle)
    }
}

fn vdd_ioctl(handle: HANDLE, code: u32, buf: &mut [u8]) -> Result<u32> {
    unsafe {
        let event = CreateEventA(None, true, false, None)?;
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut bytes_returned = 0u32;
        let res = DeviceIoControl(
            handle,
            code,
            Some(buf.as_ptr() as *const c_void),
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut bytes_returned),
            Some(&mut overlapped),
        );
        if let Err(e) = res {
            if e.code() != ERROR_IO_PENDING.to_hresult() && e.code().0 as u32 != ERROR_IO_PENDING.0
            {
                let _ = CloseHandle(event);
                return Err(anyhow!("DeviceIoControl(0x{code:08X}) failed: {e}"));
            }
        }
        let mut transferred = 0u32;
        let wait = GetOverlappedResultEx(handle, &overlapped, &mut transferred, 5000, false);
        let _ = CloseHandle(event);
        if let Err(e) = wait {
            if e.code().0 as u32 == WAIT_TIMEOUT.0 {
                return Err(anyhow!("Parsec VDD IOCTL 0x{code:08X} timed out"));
            }
            return Err(anyhow!("GetOverlappedResultEx failed: {e}"));
        }
        Ok(transferred)
    }
}

pub fn probe_vdd() -> VddStatus {
    let path_nul = match find_vdd_device_path() {
        Ok(p) => p,
        Err(e) => {
            return VddStatus {
                present: false,
                version: None,
                device_path: None,
                error: Some(e.to_string()),
            };
        }
    };
    let path_str =
        String::from_utf8_lossy(&path_nul[..path_nul.len().saturating_sub(1)]).to_string();
    match open_vdd_handle(&path_nul) {
        Ok(handle) => {
            let mut buf = [0u8; VDD_IOCTL_BUFFER_SIZE];
            let ver = vdd_ioctl(handle, VDD_IOCTL_VERSION, &mut buf)
                .ok()
                .map(|_| u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]));
            unsafe {
                let _ = CloseHandle(handle);
            }
            VddStatus {
                present: true,
                version: ver,
                device_path: Some(path_str),
                error: None,
            }
        }
        Err(e) => VddStatus {
            present: true,
            version: None,
            device_path: Some(path_str),
            error: Some(format!("interface found, open failed: {e}")),
        },
    }
}

/// Active Parsec VDD session that adds virtual displays and keeps them alive.
/// Displays are removed automatically when dropped.
pub struct ParsecVddSession {
    handle: isize,
    displays: Vec<u16>,
    stop: Arc<AtomicBool>,
    keepalive: Option<JoinHandle<()>>,
}

impl ParsecVddSession {
    pub fn open() -> Result<Self> {
        let path_nul = find_vdd_device_path()?;
        let handle = open_vdd_handle(&path_nul)?;
        let raw_h = handle.0 as isize;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let keepalive = std::thread::Builder::new()
            .name("panefly-vdd-keepalive".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    let mut buf = [0u8; 4];
                    let _ = vdd_ioctl(HANDLE(raw_h as *mut c_void), VDD_IOCTL_UPDATE, &mut buf);
                    std::thread::sleep(Duration::from_millis(50));
                }
            })?;
        Ok(Self {
            handle: raw_h,
            displays: Vec::new(),
            stop,
            keepalive: Some(keepalive),
        })
    }

    pub fn add_display(&mut self) -> Result<u16> {
        let mut buf = [0u8; VDD_IOCTL_BUFFER_SIZE];
        let h = HANDLE(self.handle as *mut c_void);
        vdd_ioctl(h, VDD_IOCTL_ADD, &mut buf)?;
        let idx = buf[0] as u16;
        let mut ping = [0u8; 4];
        let _ = vdd_ioctl(h, VDD_IOCTL_UPDATE, &mut ping);
        self.displays.push(idx);
        Ok(idx)
    }

    pub fn remove_display(&mut self, index: u16) -> Result<()> {
        let mut buf = [0u8; VDD_IOCTL_BUFFER_SIZE];
        buf[0..2].copy_from_slice(&index.to_be_bytes());
        let h = HANDLE(self.handle as *mut c_void);
        vdd_ioctl(h, VDD_IOCTL_REMOVE, &mut buf)?;
        self.displays.retain(|&i| i != index);
        Ok(())
    }

    pub fn version(&self) -> Result<u32> {
        let mut buf = [0u8; VDD_IOCTL_BUFFER_SIZE];
        vdd_ioctl(
            HANDLE(self.handle as *mut c_void),
            VDD_IOCTL_VERSION,
            &mut buf,
        )?;
        Ok(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
    }

    /// Add a Parsec VDD virtual monitor, wait for Windows to attach it, and return its `MonitorInfo`.
    pub fn add_display_and_wait(&mut self, timeout_ms: u64) -> Result<(u16, MonitorInfo)> {
        let before: std::collections::HashSet<String> = enumerate_monitors()
            .into_iter()
            .map(|m| m.device_name)
            .collect();
        let idx = self.add_display()?;
        let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
        while std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(120));
            for m in enumerate_monitors() {
                if !before.contains(&m.device_name) {
                    return Ok((idx, m));
                }
            }
        }
        Err(anyhow!(
            "Parsec VDD display index {idx} did not appear in EnumDisplayMonitors within {timeout_ms}ms"
        ))
    }
}

/// Move a top-level window onto `mon` without activating or stealing focus.
#[allow(dead_code)]
pub fn move_window_to_monitor(
    hwnd: isize,
    mon: &MonitorInfo,
    x_off: i32,
    y_off: i32,
) -> Result<()> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    unsafe {
        SetWindowPos(
            HWND(hwnd as *mut _),
            HWND_TOP,
            mon.left + x_off,
            mon.top + y_off,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
        )
        .map_err(|e| anyhow!("SetWindowPos to {} failed: {e}", mon.device_name))
    }
}

impl Drop for ParsecVddSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.keepalive.take() {
            let _ = t.join();
        }
        let h = HANDLE(self.handle as *mut c_void);
        for idx in std::mem::take(&mut self.displays) {
            let mut buf = [0u8; VDD_IOCTL_BUFFER_SIZE];
            buf[0..2].copy_from_slice(&idx.to_be_bytes());
            let _ = vdd_ioctl(h, VDD_IOCTL_REMOVE, &mut buf);
        }
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}
