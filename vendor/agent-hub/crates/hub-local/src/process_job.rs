//! A profile lifetime barrier and one independently cancellable job per CLI.
//! All native handles are non-inheritable. Only the original suspended process
//! handle is assigned, and no numeric PID is ever used to terminate a process.
use std::{
    io::{self, Error},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::{null, null_mut},
    sync::Arc,
    time::Duration,
};
#[path = "process_job_launch.rs"]
mod launch;
pub use launch::Process;
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, GetHandleInformation, GetLastError, HANDLE, HANDLE_FLAG_INHERIT,
        SetLastError, WAIT_TIMEOUT,
    },
    System::JobObjects::{
        CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    },
};

fn checked(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

// Shared by backend launches and Git capture, even across Tokio runtimes.
// The handle only closes at process termination.
static PROFILE: std::sync::OnceLock<Job> = std::sync::OnceLock::new();

pub struct Job {
    handle: OwnedHandle,
    // Job accounting can reach zero before the process handle is signaled.
    primary: Option<Arc<OwnedHandle>>,
}
impl Job {
    pub(crate) fn handle(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }
    fn new(name: Option<&[u16]>) -> io::Result<Self> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let mut flags = 0;
        let (raw, status) = super::windows::with_job_security(|security| {
            // SAFETY: the non-inheritable descriptor remains alive through the
            // call, and the optional name is a private NUL-terminated buffer.
            unsafe {
                SetLastError(0);
                let raw = CreateJobObjectW(security, name.map_or(null(), <[u16]>::as_ptr));
                (raw, GetLastError())
            }
        })?;
        if raw.is_null() {
            return Err(Error::from_raw_os_error(status as i32));
        }
        let existing = status == ERROR_ALREADY_EXISTS;
        // SAFETY: own the new handle even on collision. Both buffers are live and ABI-sized.
        unsafe {
            let handle = OwnedHandle::from_raw_handle(raw);
            if existing {
                return Err(Error::other("Foreground profile still active"));
            }
            checked(GetHandleInformation(raw, &mut flags))?;
            super::require(flags & HANDLE_FLAG_INHERIT == 0)?;
            checked(SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of_val(&info) as u32,
            ))?;
            Ok(Self {
                handle,
                primary: None,
            })
        }
    }

    /// Reject an existing object, never attach to or terminate a previous owner's job.
    pub fn bind_profile(data: &Path) -> io::Result<()> {
        let profile = super::expected_profile(data)?;
        let name: Vec<_> = format!("Global\\agent-hub-{profile}\0")
            .encode_utf16()
            .collect();
        PROFILE
            .set(Self::new(Some(&name))?)
            .map_err(|_| Error::other("Foreground profile already bound"))
    }

    pub(crate) fn anonymous() -> io::Result<Self> {
        Self::new(None)
    }

    fn active(&self) -> io::Result<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the job remains open and the writable buffer matches the selected class.
        unsafe {
            checked(QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                std::mem::size_of_val(&info) as u32,
                null_mut(),
            ))?;
        }
        Ok(info.ActiveProcesses)
    }

    pub fn cancel(&self) -> io::Result<()> {
        if self.active()? == 0 {
            return Ok(());
        }
        // SAFETY: only the owned per-command job is passed, never a recovered process ID.
        unsafe { checked(TerminateJobObject(self.handle.as_raw_handle(), 1)) }.or_else(|error| {
            if self.active()? == 0 {
                Ok(())
            } else {
                Err(error)
            }
        })
    }

    pub async fn drain(&self) -> io::Result<()> {
        self.drain_for(Duration::from_secs(3)).await
    }

    async fn drain_for(&self, limit: Duration) -> io::Result<()> {
        let deadline = tokio::time::Instant::now() + limit;
        while self.active()? != 0
            || matches!(&self.primary, Some(handle) if launch::exit_status(handle)?.is_none())
        {
            if tokio::time::Instant::now() >= deadline {
                self.cancel()?;
                return Err(Error::new(
                    io::ErrorKind::TimedOut,
                    "Job still active after termination",
                ));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_existing_job_without_changing_it() -> io::Result<()> {
        let name: Vec<_> = format!("Local\\hub-test-{}\0", std::process::id())
            .encode_utf16()
            .collect();
        let original = Job::new(Some(&name))?;
        assert!(Job::new(Some(&name)).is_err());
        assert_eq!(original.active()?, 0);
        drop(original);
        Job::new(Some(&name)).map(drop)
    }
}
