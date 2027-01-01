//! Job object that holds every process of a hidden desktop, so stop ends the whole tree.

use anyhow::{anyhow, Result};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, OpenJobObjectW, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

const JOB_OBJECT_QUERY: u32 = 0x0004;
const JOB_OBJECT_TERMINATE: u32 = 0x0008;
const MAX_PIDS: usize = 1024;

#[repr(C)]
struct ProcessIdList {
    assigned: u32,
    in_list: u32,
    pids: [usize; MAX_PIDS],
}

pub struct Job(HANDLE);

// A job handle is a process-wide kernel handle with no thread affinity.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

pub const EXEC_JOB_PREFIX: &str = "Local\\panefly-exec-";

pub fn desktop_job_name(desktop: &str) -> String {
    format!("Local\\panefly-job-{desktop}")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

impl Job {
    /// Processes are killed when the last handle closes. The first owner of a desktop gets
    /// the name; a later one gets a private job, so its stop cannot kill the owner's processes.
    pub fn create(name: &str) -> Result<(Self, bool)> {
        unsafe {
            let n = wide(name);
            let mut handle = CreateJobObjectW(None, PCWSTR(n.as_ptr()))?;
            let owner = GetLastError() != ERROR_ALREADY_EXISTS;
            if !owner {
                let _ = CloseHandle(handle);
                handle = CreateJobObjectW(None, PCWSTR::null())?;
            }
            let job = Job(handle);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of_val(&info) as u32,
            )
            .map_err(|e| anyhow!("SetInformationJobObject: {e}"))?;
            Ok((job, owner))
        }
    }

    /// Opens another process's job to end it later.
    pub fn open(name: &str) -> Result<Self> {
        let n = wide(name);
        let access = JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE;
        let h = unsafe { OpenJobObjectW(access, false, PCWSTR(n.as_ptr())) }
            .map_err(|e| anyhow!("OpenJobObjectW({name}): {e}"))?;
        Ok(Job(h))
    }

    pub fn assign(&self, process: HANDLE) -> Result<()> {
        unsafe { AssignProcessToJobObject(self.0, process) }
            .map_err(|e| anyhow!("AssignProcessToJobObject: {e}"))
    }

    pub fn pids(&self) -> Vec<u32> {
        let mut list = Box::new(ProcessIdList {
            assigned: 0,
            in_list: 0,
            pids: [0; MAX_PIDS],
        });
        // More than MAX_PIDS processes reports ERROR_MORE_DATA with a partial list.
        let _ = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                &mut *list as *mut _ as *mut c_void,
                std::mem::size_of::<ProcessIdList>() as u32,
                None,
            )
        };
        let n = (list.in_list as usize).min(MAX_PIDS);
        list.pids[..n].iter().map(|&p| p as u32).collect()
    }

    /// Kills every process in the job and waits until they are gone.
    pub fn terminate(&self) -> Vec<u32> {
        let pids = self.pids();
        unsafe {
            let _ = TerminateJobObject(self.0, 0);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.pids().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        pids
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
