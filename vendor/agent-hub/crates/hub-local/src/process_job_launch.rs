//! Create with a job list, not an assignment after spawn. Even a crash in
//! CreateProcessW itself leaves no unowned suspended executable.
use super::*;
use crate::windows::{
    opinion::{Attributes, quote},
    wide,
};
use std::{
    ffi::OsString,
    os::windows::{ffi::OsStrExt, process::ExitStatusExt},
    process::{self, ExitStatus},
};
use windows_sys::Win32::{
    Foundation::{SetHandleInformation, WAIT_OBJECT_0},
    System::Threading::*,
};

pub struct Process {
    pub stdin: Option<process::ChildStdin>,
    pub stdout: Option<process::ChildStdout>,
    pub stderr: Option<process::ChildStderr>,
    handle: Arc<OwnedHandle>,
}

impl Process {
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        exit_status(&self.handle)
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

pub(super) fn exit_status(process: &OwnedHandle) -> io::Result<Option<ExitStatus>> {
    let handle = process.as_raw_handle();
    let mut code = 0;
    // SAFETY: the caller holds the process handle throughout both calls.
    unsafe {
        match WaitForSingleObject(handle, 0) {
            WAIT_TIMEOUT => return Ok(None),
            WAIT_OBJECT_0 => checked(GetExitCodeProcess(handle, &mut code))?,
            _ => return Err(Error::last_os_error()),
        }
    }
    Ok(Some(ExitStatus::from_raw(code)))
}

fn environment(cmd: &process::Command, clean: bool) -> io::Result<Vec<u16>> {
    let mut vars = std::collections::BTreeMap::new();
    let mut add = |name: OsString, val: Option<OsString>| -> io::Result<()> {
        let key = name.to_str().ok_or_else(crate::deny)?.to_uppercase();
        crate::require(!key.is_empty() && !key.contains(['=', '\0']))?;
        match val {
            Some(val) => {
                vars.insert(key, (name, val));
            }
            None => {
                vars.remove(&key);
            }
        }
        Ok(())
    };
    if !clean {
        for (name, value) in std::env::vars_os() {
            add(name, Some(value))?;
        }
    }
    for (name, value) in cmd.get_envs() {
        add(name.to_owned(), value.map(ToOwned::to_owned))?;
    }
    let mut block = Vec::new();
    for (name, value) in vars.values() {
        block.extend(name.encode_wide());
        block.push(b'=' as u16);
        block.extend(wide(value)?);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

impl Job {
    /// Explicit backend environment contract. All three streams are piped.
    pub fn spawn(
        command: tokio::process::Command,
        release: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<(Self, Process)> {
        launch(command.into_std(), PROFILE.get(), false, |_| release())
    }

    /// Git capture inherits only the environment explicitly supplied by the caller.
    pub fn spawn_clean(command: process::Command) -> io::Result<(Self, Process)> {
        launch(command, PROFILE.get(), true, |_| Ok(()))
    }
}

fn launch(
    cmd: process::Command,
    profile: Option<&Job>,
    clean: bool,
    before_resume: impl FnOnce(u32) -> io::Result<()>,
) -> io::Result<(Job, Process)> {
    let path = Path::new(cmd.get_program());
    crate::require(
        path.is_absolute()
            && path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe")),
    )?;
    let program = wide(cmd.get_program())?;
    let mut line = quote(
        std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(ToOwned::to_owned),
    )?;
    let cwd = cmd
        .get_current_dir()
        .map(|p| wide(p.as_os_str()))
        .transpose()?;
    let mut env = environment(&cmd, clean)?;
    let mut job = Job::anonymous()?;
    let jobs = [job.handle()];
    let nested = [profile.map_or(null_mut(), Job::handle), job.handle()];
    let (input, writer) = io::pipe()?;
    let (reader, output) = io::pipe()?;
    let (errors, err) = io::pipe()?;
    let handles = [
        input.as_raw_handle(),
        output.as_raw_handle(),
        err.as_raw_handle(),
    ];
    let mut attrs = Attributes::new(2)?;
    let mut start = STARTUPINFOEXW::default();
    start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    start.StartupInfo.hStdInput = handles[0];
    start.StartupInfo.hStdOutput = handles[1];
    start.StartupInfo.hStdError = handles[2];
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: Job and pipe handles are live, and attribute backing arrays
    // outlive the attribute list. All strings and the environment are NUL
    // terminated. Process and thread handles transfer exactly once.
    let (process, thread) = unsafe {
        if profile.is_some() {
            attrs.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, &nested)?;
        } else {
            attrs.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        }
        attrs.add(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
        start.lpAttributeList = attrs.ptr();
        for h in handles {
            checked(SetHandleInformation(
                h,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ))?;
        }
        checked(CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            env.as_mut_ptr().cast(),
            cwd.as_ref().map_or(null(), Vec::as_ptr),
            &start.StartupInfo,
            &mut info,
        ))?;
        (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    drop(attrs);
    drop((input, output, err));
    for owner in [Some(&job), profile].into_iter().flatten() {
        let mut member = 0;
        // SAFETY: both handles remain live until after the membership check.
        unsafe {
            checked(IsProcessInJob(
                process.as_raw_handle(),
                owner.handle(),
                &mut member,
            ))?;
        }
        crate::require(member != 0)?;
    }
    let process = Arc::new(process);
    job.primary = Some(Arc::clone(&process));
    before_resume(info.dwProcessId)?;
    // SAFETY: resume the exact primary thread returned by CreateProcessW.
    crate::require(unsafe { ResumeThread(thread.as_raw_handle()) } == 1)?;
    Ok((
        job,
        Process {
            handle: process,
            stdin: Some(OwnedHandle::from(writer).into()),
            stdout: Some(OwnedHandle::from(reader).into()),
            stderr: Some(OwnedHandle::from(errors).into()),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Instant};

    const ROLE: &str = "HUB_TEST_JOB_BEFORE_RESUME";
    fn helper(role: &str) -> io::Result<process::Command> {
        let mut cmd = process::Command::new(std::env::current_exe()?);
        cmd.args(["--exact", "process_job::launch::tests::pre_resume_fixture"])
            .env(ROLE, role);
        Ok(cmd)
    }

    #[test]
    fn clean_environment_preserves_only_explicit_entries() -> io::Result<()> {
        let mut cmd = process::Command::new("unused.exe");
        cmd.env_clear()
            .env("B", "value")
            .env("A", "á")
            .env_remove("PATH");
        let block = environment(&cmd, true)?;
        assert_eq!(String::from_utf16_lossy(&block), "A=á\0B=value\0\0");
        cmd.env("BAD", "x\0injected=true");
        assert!(environment(&cmd, true).is_err());
        Ok(())
    }

    #[test]
    fn pre_resume_fixture() -> io::Result<()> {
        match std::env::var(ROLE).as_deref() {
            Ok("owner") => {
                let profile = Job::anonymous()?;
                launch(helper("target")?, Some(&profile), false, |pid| {
                    fs::write("pid.tmp", pid.to_le_bytes())?;
                    fs::rename("pid.tmp", "child.pid")?;
                    std::thread::sleep(Duration::from_secs(15));
                    Err(Error::other("Test owner survived deadline"))
                })?;
            }
            Ok("sleep") => std::thread::sleep(Duration::from_secs(30)),
            Ok("target") => fs::write("executed", [])?,
            _ => {}
        }
        Ok(())
    }

    #[test]
    fn drain_timeout_cancels_only_its_job() -> io::Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let profile = Job::anonymous()?;
                let (a, mut first) = launch(helper("sleep")?, Some(&profile), false, |_| Ok(()))?;
                let (b, mut other) = launch(helper("sleep")?, Some(&profile), false, |_| Ok(()))?;
                let result = a.drain_for(Duration::from_millis(50)).await;
                assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::TimedOut));
                a.drain().await?;
                assert_eq!(first.try_wait()?.and_then(|status| status.code()), Some(1));
                // A Windows console helper can share the surviving job. Account for
                // every process in that job, including any descendants.
                assert_eq!(a.active()?, 0);
                assert!(other.try_wait()?.is_none());
                let survivors = b.active()?;
                assert!(survivors > 0);
                assert_eq!(profile.active()?, survivors);
                profile.cancel()?;
                b.drain().await?;
                assert_eq!(other.try_wait()?.and_then(|status| status.code()), Some(1));
                profile.drain().await?;
                assert_eq!(a.active()? + b.active()?, 0);
                assert_eq!(profile.active()?, 0);
                Ok(())
            })
    }

    #[test]
    fn revoked_after_create_does_not_resume() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut command = helper("target")?;
        command.current_dir(dir.path());
        let profile = Job::anonymous()?;
        let mut checked = false;
        let result = launch(command, Some(&profile), false, |_| {
            checked = true;
            assert_eq!(profile.active()?, 1);
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        assert!(checked);
        assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied));
        let deadline = Instant::now() + Duration::from_secs(5);
        while profile.active()? > 0 {
            crate::require(Instant::now() < deadline)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!dir.path().join("executed").exists());
        Ok(())
    }

    #[test]
    fn owner_crash_before_resume_reaps_the_suspended_process() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut owner = helper("owner")?.current_dir(dir.path()).spawn()?;
        let result = (|| {
            let path = dir.path().join("child.pid");
            let deadline = Instant::now() + Duration::from_secs(8);
            while !path.try_exists()? {
                crate::require(owner.try_wait()?.is_none() && Instant::now() < deadline)?;
                std::thread::sleep(Duration::from_millis(10));
            }
            let child = u32::from_le_bytes(fs::read(path)?.try_into().map_err(|_| crate::deny())?);
            // SAFETY: only open a wait-only handle to the live fixture child.
            unsafe {
                let raw = OpenProcess(PROCESS_SYNCHRONIZE, 0, child);
                crate::require(!raw.is_null())?;
                let process = OwnedHandle::from_raw_handle(raw);
                crate::require(WaitForSingleObject(raw, 0) == WAIT_TIMEOUT)?;
                Ok::<_, io::Error>(process)
            }
        })();
        owner.kill()?;
        owner.wait()?;
        let process = result?;
        // SAFETY: the original child is still pinned by our wait handle.
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 5000) },
            WAIT_OBJECT_0
        );
        assert!(!dir.path().join("executed").exists());
        Ok(())
    }
}
