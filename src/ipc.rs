//! Secure localhost IPC:
//! - Windows: user-only ACL folder under `%LOCALAPPDATA%\panefly\door`, key from `BCryptGenRandom`
//! - Unix: `0700` directory under the app data dir, key from the OS RNG
//! - Loopback-only (`127.0.0.1`), newline-delimited JSON, max 64 KB per line.

use anyhow::{anyhow, Result};
use std::fs::{self, File};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
#[cfg(windows)]
use std::ptr::null_mut;
#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_ALREADY_EXISTS, HLOCAL};
#[cfg(windows)]
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
#[cfg(windows)]
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
#[cfg(windows)]
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT};
#[cfg(windows)]
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const DOOR_LEN: usize = 2 + 32;
pub const MAX_LINE_BYTES: usize = 65_536;

pub fn door_dir() -> PathBuf {
    crate::config::app_data_dir().join("door")
}

#[cfg(windows)]
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

#[cfg(windows)]
fn current_user_sid_string() -> Result<String> {
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| anyhow!("OpenProcessToken: {e}"))?;
        let mut buf = vec![0u64; 32];
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            (buf.len() * 8) as u32,
            &mut ret_len,
        );
        let _ = CloseHandle(token);
        ok.map_err(|e| anyhow!("GetTokenInformation: {e}"))?;
        let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
        let mut str_ptr = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut str_ptr)
            .map_err(|e| anyhow!("ConvertSidToStringSidW: {e}"))?;
        let mut len = 0usize;
        while *str_ptr.0.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(str_ptr.0, len));
        let _ = LocalFree(HLOCAL(str_ptr.0 as *mut _));
        Ok(s)
    }
}

pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(windows)]
    {
        let me = current_user_sid_string()?;
        let sddl = format!("O:{me}D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)");
        let sddl_w: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let dir_w = wide(dir.as_os_str());
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl_w.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .map_err(|e| anyhow!("SDDL conversion failed: {e}"))?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let res = CreateDirectoryW(PCWSTR(dir_w.as_ptr()), Some(&sa));
            let _ = LocalFree(HLOCAL(sd.0));
            if let Err(e) = res {
                if e.code() != ERROR_ALREADY_EXISTS.to_hresult()
                    && (e.code().0 as u32) != ERROR_ALREADY_EXISTS.0
                {
                    return Err(anyhow!("CreateDirectoryW({}): {e}", dir.display()));
                }
            }
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(anyhow!(
                "door dir refused (not a regular directory): {}",
                dir.display()
            ));
        }
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !dir.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(anyhow!(
                "door dir refused (not a regular directory): {}",
                dir.display()
            ));
        }
        let mut perms = meta.permissions();
        perms.set_mode(0o700);
        fs::set_permissions(dir, perms)?;
        Ok(())
    }
}

pub fn random_key() -> Result<[u8; 32]> {
    let mut key = [0u8; 32];
    #[cfg(windows)]
    {
        let status = unsafe { BCryptGenRandom(None, &mut key, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status.is_err() {
            return Err(anyhow!("BCryptGenRandom failed: {status:?}"));
        }
        let _ = null_mut::<u8>();
        return Ok(key);
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut f = File::open("/dev/urandom")?;
        f.read_exact(&mut key)?;
        Ok(key)
    }
}

pub struct DoorServer {
    pub listener: TcpListener,
    pub key: [u8; 32],
    pub dir: PathBuf,
    pub port: u16,
}

impl DoorServer {
    pub fn bind(dir: PathBuf) -> Result<Self> {
        ensure_private_dir(&dir)?;
        let key = random_key()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let tmp = dir.join("door.new");
        let final_path = dir.join("door");
        {
            let mut f = File::create(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = f.metadata()?.permissions();
                perms.set_mode(0o600);
                f.set_permissions(perms)?;
            }
            f.write_all(&port.to_le_bytes())?;
            f.write_all(&key)?;
        }
        fs::rename(&tmp, &final_path)?;
        Ok(Self {
            listener,
            key,
            dir,
            port,
        })
    }
}

impl Drop for DoorServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join("door"));
        let _ = fs::remove_file(self.dir.join("door.new"));
    }
}

pub fn connect_door(dir: &Path) -> Result<(TcpStream, [u8; 32])> {
    let raw = fs::read(dir.join("door"))?;
    if raw.len() != DOOR_LEN {
        return Err(anyhow!("invalid door file size: {}", raw.len()));
    }
    let port = u16::from_le_bytes([raw[0], raw[1]]);
    let mut key = [0u8; 32];
    key.copy_from_slice(&raw[2..]);
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    Ok((stream, key))
}

pub fn verify_key_hex(expected: &[u8; 32], got_hex: &str) -> bool {
    if got_hex.len() != 64 {
        return false;
    }
    let mut diff = 0u8;
    for (i, b) in expected.iter().enumerate() {
        let slice = &got_hex[i * 2..i * 2 + 2];
        match u8::from_str_radix(slice, 16) {
            Ok(v) => diff |= v ^ b,
            Err(_) => return false,
        }
    }
    diff == 0
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}
