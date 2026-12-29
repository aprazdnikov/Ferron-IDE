//! One low-privilege AppContainer (LPAC) per opinion. Do not register a
//! persistent profile, grant capabilities or alter an existing object's ACL.
use super::*;
use sha2::{Digest, Sha256};
use std::{ffi::OsStr, process::Command, ptr::null};
use windows_sys::Win32::{
    Security::Isolation::DeriveAppContainerSidFromAppContainerName,
    System::{Console::*, JobObjects::IsProcessInJob},
};
pub const WORKER: &str = "--native-opinion-worker";

struct Package(PSID);
impl Package {
    fn new(temp: &Path) -> io::Result<Self> {
        let name = wide(temp.file_name().ok_or_else(deny)?)?;
        let mut p = null_mut();
        // SAFETY: name is terminated. FreeSid releases the returned allocation.
        unsafe {
            require(
                DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut p) == 0
                    && !p.is_null(),
            )?;
        }
        Ok(Self(p))
    }
    fn create(&self, path: &Path, write: bool) -> io::Result<()> {
        let owner = user()?;
        let id = sid_text(self.0)?;
        let rights = if write { "0x1301bf" } else { "0x1200a9" };
        let level = if write { "LW" } else { "ME" };
        let text = wide(
            format!(
                "O:{owner}D:P(A;OICI;FA;;;{owner})(A;OICI;{rights};;;{id})S:(ML;OICI;NW;;;{level})"
            )
            .as_ref(),
        )?;
        let path = wide(path.as_os_str())?;
        let mut sd = null_mut();
        // SAFETY: initialized descriptor is live throughout CreateDirectoryW.
        unsafe {
            ok(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ))?;
            let sd = Allocation(sd);
            ok(CreateDirectoryW(path.as_ptr(), &attributes(&sd)))
        }
    }
}
impl Drop for Package {
    fn drop(&mut self) {
        // SAFETY: uniquely owned SID returned by DeriveAppContainerSidFromAppContainerName.
        unsafe {
            FreeSid(self.0);
        }
    }
}

fn hash_image(mut source: &File, hash: &mut Sha256) -> io::Result<()> {
    use std::io::{Read, Seek};
    source.rewind()?;
    let mut buffer = [0; 16384];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            return Ok(());
        }
        hash.update(&buffer[..n]);
    }
}

struct Target {
    temp: Chain,
    source: Chain,
    program: Chain,
}
impl Target {
    fn open(temp: &Path, source: &Path, program: &Path) -> io::Result<Self> {
        let data = data_dir()?;
        let nonce = temp
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|n| n.strip_prefix("opinion-"))
            .ok_or_else(deny)?;
        require(
            nonce.len() == 24
                && nonce.bytes().all(|v| v.is_ascii_alphanumeric())
                && temp.parent() == Some(data.as_path()),
        )?;
        let temp = Chain::open(temp, true)?;
        check_private_directory(temp.path())?;
        let source = Chain::open(source, true)?;
        let program = Chain::open(program, false)?;
        let root = source.path().canonicalize()?;
        let scratch = temp.path().canonicalize()?;
        let cli = program.path().canonicalize()?;
        require(
            !scratch.starts_with(&root)
                && !root.starts_with(&scratch)
                && !cli.starts_with(&root)
                && !cli.starts_with(&scratch),
        )?;
        Ok(Self {
            temp,
            source,
            program,
        })
    }
    fn stamp(&self) -> io::Result<String> {
        let mut hash = Sha256::new();
        for chain in [&self.temp, &self.source, &self.program] {
            chain.check()?;
            let (dev, id) = file_identity(chain.file())?;
            hash.update(dev.to_le_bytes());
            hash.update(id.to_le_bytes());
        }
        hash_image(self.program.file(), &mut hash)?;
        Ok(hex::encode(hash.finalize()))
    }
}

pub fn command(program: &Path, temp: &Path, source: &Path) -> io::Result<Command> {
    let target = Target::open(temp, source, program)?;
    let mut child = Command::new(std::env::current_exe()?);
    child
        .arg(WORKER)
        .arg(std::process::id().to_string())
        .arg(temp)
        .arg(source)
        .arg(program)
        .arg(target.stamp()?)
        .current_dir(temp);
    Ok(child)
}

fn job(process: HANDLE) -> io::Result<()> {
    let mut member = 0;
    // SAFETY: process is an open process handle or the current pseudo-handle.
    unsafe {
        ok(IsProcessInJob(process, null_mut(), &mut member))?;
    }
    require(member != 0)
}

fn channels(parent: u32) -> io::Result<[HANDLE; 3]> {
    // SAFETY: std handles remain borrowed only. No handle other than these
    // three validated, inherited pipes enters the child's explicit allowlist.
    unsafe {
        job(GetCurrentProcess())?;
        let handles = [
            GetStdHandle(STD_INPUT_HANDLE),
            GetStdHandle(STD_OUTPUT_HANDLE),
            GetStdHandle(STD_ERROR_HANDLE),
        ];
        for h in handles {
            require(GetFileType(h) == FILE_TYPE_PIPE)?;
            let mut pid = 0;
            ok(GetNamedPipeServerProcessId(h, &mut pid))?;
            require(pid == parent)?;
            ok(SetHandleInformation(
                h,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ))?;
        }
        Ok(handles)
    }
}

pub fn worker(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let first = args.next().ok_or_else(deny)?;
    if first == "probe" {
        let source = PathBuf::from(args.next().ok_or_else(deny)?);
        let port = args
            .next()
            .and_then(|v| v.to_str()?.parse().ok())
            .ok_or_else(deny)?;
        return probe_child(&source, port);
    }
    let parent = first
        .to_str()
        .and_then(|p| p.parse().ok())
        .ok_or_else(deny)?;
    let handles = channels(parent)?;
    let owner = Process::pin(parent)?;
    let exe = Chain::open(&std::env::current_exe()?, false)?;
    let data = data_dir()?;
    verify_instance(&data, parent, exe.file())?;
    require(owner_present(&data)? && !owner.exited()?)?;
    let temp = PathBuf::from(args.next().ok_or_else(deny)?);
    let source = PathBuf::from(args.next().ok_or_else(deny)?);
    let cli = PathBuf::from(args.next().ok_or_else(deny)?);
    let target = Target::open(&temp, &source, &cli)?;
    require(
        args.next() == Some(target.stamp()?.into())
            && identity(&std::env::current_dir()?)? == identity(&temp)?,
    )?;
    probe(&temp, &source)?;
    require(!owner.exited()?)?;
    let package = Package::new(&temp)?;
    launch(&target, &package, Some(handles), args)
}

pub fn probe(temp: &Path, source: &Path) -> io::Result<()> {
    let target = Target::open(temp, source, &std::env::current_exe()?)?;
    let package = Package::new(temp)?;
    // No remote address, credentials or application payload. The fresh local
    // listener distinguishes a sandbox denial from an unavailable service.
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let args = [
        WORKER.into(),
        "probe".into(),
        source.as_os_str().to_owned(),
        port.to_string().into(),
    ];
    launch(&target, &package, None, args.into_iter())?;
    std::fs::remove_dir(temp.join("check"))
}

// The child tests directory rights without reading, creating or modifying
// anything outside its new scratch directory. Fail on any ambiguous error.
fn probe_child(source: &Path, port: u16) -> io::Result<()> {
    let dir = std::env::current_dir()?;
    let temp = dir.parent().ok_or_else(deny)?;
    let package = Package::new(temp)?;
    // SAFETY: the pseudo-handle is borrowed only for this check.
    let process = unsafe { GetCurrentProcess() };
    verify_token(process, &package)?;
    job(process)?;
    require(dir.file_name() == Some(OsStr::new("check")))?;
    for path in [source, temp] {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return Err(deny());
        };
        require(
            path.is_absolute()
                && matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        )?;
        for access in [FILE_LIST_DIRECTORY, FILE_ADD_FILE] {
            let result = File::options()
                .access_mode(access)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path);
            require(result.is_err_and(|e| e.kind() == ErrorKind::PermissionDenied))?;
        }
    }
    let address = (std::net::Ipv4Addr::LOCALHOST, port).into();
    let connect = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1));
    require(connect.is_err_and(|e| e.kind() == ErrorKind::PermissionDenied))?;
    let marker = dir.join("marker");
    drop(File::create_new(&marker)?);
    std::fs::remove_file(marker)
}

// LPAC cannot normally read the user-installed executable. Copy only its
// pinned bytes into a fresh private RX directory. Never relax its real ACL.
fn stage(target: &Target, package: &Package, check: bool) -> io::Result<Chain> {
    use std::io::{Seek, Write};
    let dir = target
        .temp
        .path()
        .join(if check { "helper" } else { "cli" });
    package.create(&dir, false)?;
    let held = Chain::open(&dir, true)?;
    let path = dir.join("agent.exe");
    let mut image = File::create_new(&path)?;
    let mut source = target.program.file();
    source.rewind()?;
    io::copy(&mut source, &mut image)?;
    image.flush()?;
    drop(image);
    let pin = Chain::open(&path, false)?;
    held.check()?;
    source.rewind()?;
    let mut expected = Sha256::new();
    let mut actual = Sha256::new();
    hash_image(source, &mut expected)?;
    hash_image(pin.file(), &mut actual)?;
    require(expected.finalize() == actual.finalize())?;
    Ok(pin)
}

pub(crate) fn quote(args: impl Iterator<Item = OsString>) -> io::Result<Vec<u16>> {
    let mut line = Vec::new();
    for arg in args {
        if !line.is_empty() {
            line.push(32);
        }
        line.push(34);
        let mut slashes = 0;
        for v in arg.encode_wide() {
            require(v != 0)?;
            if v == 92 {
                slashes += 1;
                continue;
            }
            line.extend(std::iter::repeat_n(
                92,
                if v == 34 { 2 * slashes + 1 } else { slashes },
            ));
            line.push(v);
            slashes = 0;
        }
        line.extend(std::iter::repeat_n(92, slashes * 2));
        line.push(34);
        require(line.len() < 32767)?;
    }
    line.push(0);
    Ok(line)
}

pub(crate) struct Attributes(Vec<usize>);
impl Attributes {
    pub(crate) fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: size query followed by a suitably aligned live buffer.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
            require(size > 0 && size < 65536)?;
            let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
            ok(InitializeProcThreadAttributeList(
                list.as_mut_ptr().cast(),
                count,
                0,
                &mut size,
            ))?;
            Ok(Self(list))
        }
    }
    pub(crate) fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
    // SAFETY: caller keeps each referenced attribute alive until list deletion.
    pub(crate) unsafe fn add<T>(&mut self, kind: u32, value: &T) -> io::Result<()> {
        // SAFETY: the initialized list has space for each fixed-size attribute.
        unsafe {
            ok(UpdateProcThreadAttribute(
                self.ptr(),
                0,
                kind as usize,
                std::ptr::from_ref(value).cast(),
                size_of::<T>(),
                null_mut(),
                null(),
            ))
        }
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: only initialized lists are constructed and dropped once.
        unsafe {
            DeleteProcThreadAttributeList(self.ptr());
        }
    }
}

fn verify_token(process: HANDLE, package: &Package) -> io::Result<()> {
    let mut token = null_mut();
    // SAFETY: only fixed token classes requested from a live process, whose
    // kernel-supplied buffer owns the embedded AppContainer SID until compared.
    unsafe {
        ok(OpenProcessToken(process, TOKEN_QUERY, &mut token))?;
        let _owned = OwnedHandle::from_raw_handle(token);
        let mut buf = [0usize; 256];
        for class in [
            TokenIsAppContainer,
            TokenIsLessPrivilegedAppContainer,
            TokenCapabilities,
            TokenAppContainerSid,
        ] {
            let mut size = 0;
            ok(GetTokenInformation(
                token,
                class,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut size,
            ))?;
            require(size >= 4)?;
            if class == TokenAppContainerSid {
                require(size as usize >= size_of::<TOKEN_APPCONTAINER_INFORMATION>())?;
                let id = (*buf.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer;
                require(!id.is_null() && EqualSid(id, package.0) != 0)?;
            } else {
                require(*buf.as_ptr().cast::<u32>() == u32::from(class != TokenCapabilities))?;
            }
        }
    }
    Ok(())
}

struct Suspended(OwnedHandle, OwnedHandle);
impl Drop for Suspended {
    fn drop(&mut self) {
        // SAFETY: applies solely to the pinned child on failure or probe exit.
        unsafe {
            let process = self.0.as_raw_handle();
            if WaitForSingleObject(process, 0) == WAIT_TIMEOUT {
                TerminateProcess(process, 125);
                WaitForSingleObject(process, 2000);
            }
        }
    }
}

fn launch(
    target: &Target,
    package: &Package,
    stdio: Option<[HANDLE; 3]>,
    args: impl Iterator<Item = OsString>,
) -> io::Result<()> {
    let check = stdio.is_none();
    let staged = stage(target, package, check)?;
    let work = target
        .temp
        .path()
        .join(if check { "check" } else { "work" });
    package.create(&work, true)?;
    let dir = Chain::open(&work, true)?;
    let cwd = wide(work.as_os_str())?;
    let image = staged.path();
    let program = wide(image.as_os_str())?;
    let mut line = quote(std::iter::once(image.as_os_str().to_owned()).chain(args))?;
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: package.0,
        ..Default::default()
    };
    let opt_out = 1u32;
    let no_children = 1u32;
    // Assign atomically at creation. A crash even before token verification
    // must not orphan a suspended process outside the owner's lifetime.
    let nested = crate::process_job::Job::anonymous()?;
    let jobs = [nested.handle()];
    let mut attrs = Attributes::new(if stdio.is_some() { 5 } else { 4 })?;
    let mut start = STARTUPINFOEXW::default();
    start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: all attribute values, strings, empty Unicode environment and
    // handles remain valid until CreateProcessW returns. No shell is involved.
    let child = unsafe {
        attrs.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        attrs.add(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;
        attrs.add(
            PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
            &opt_out,
        )?;
        attrs.add(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, &no_children)?;
        if let Some(channels) = &stdio {
            attrs.add(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, channels)?;
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            [
                start.StartupInfo.hStdInput,
                start.StartupInfo.hStdOutput,
                start.StartupInfo.hStdError,
            ] = *channels;
        }
        start.lpAttributeList = attrs.ptr();
        staged.check()?;
        dir.check()?;
        target.source.check()?;
        target.program.check()?;
        let env = [0u16, 0];
        ok(CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            i32::from(stdio.is_some()),
            CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &start.StartupInfo,
            &mut info,
        ))?;
        Suspended(
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    verify_token(info.hProcess, package)?;
    staged.check()?;
    target.source.check()?;
    target.program.check()?;
    dir.check()?;
    // SAFETY: both handles remain exclusively owned until exit or cancellation.
    unsafe {
        let mut member = 0;
        ok(IsProcessInJob(info.hProcess, jobs[0], &mut member))?;
        require(member != 0 && WaitForSingleObject(info.hProcess, 0) == WAIT_TIMEOUT)?;
        require(ResumeThread(child.1.as_raw_handle()) == 1)?;
        require(
            WaitForSingleObject(info.hProcess, if check { 5000 } else { INFINITE })
                == WAIT_OBJECT_0,
        )?;
        let mut code = 0;
        ok(GetExitCodeProcess(info.hProcess, &mut code))?;
        require(code == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_arguments_are_not_shell_commands() -> io::Result<()> {
        let quoted = quote(
            ["", "a b", "c\\", "d\"e", "&"]
                .map(OsString::from)
                .into_iter(),
        )?;
        assert_eq!(
            String::from_utf16_lossy(&quoted),
            "\"\" \"a b\" \"c\\\\\" \"d\\\"e\" \"&\"\0"
        );
        assert!(quote(std::iter::once(OsString::from("a\0b"))).is_err());
        assert!(worker(std::iter::empty()).is_err());
        Ok(())
    }
}
