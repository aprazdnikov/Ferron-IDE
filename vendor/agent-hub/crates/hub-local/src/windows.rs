pub mod opinion;
use super::*;
use std::{
    ffi::OsString,
    fs::File,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null_mut,
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{Pipes::*, Threading::*},
};
pub type Client = NamedPipeClient;

struct Allocation(*mut std::ffi::c_void);
impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: this type exclusively owns LocalAlloc results from Win32.
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn ok(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}
pub(crate) fn wide(s: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    let mut v = s.encode_wide().collect::<Vec<_>>();
    require(!v.contains(&0))?;
    v.push(0);
    Ok(v)
}
fn sid(process: HANDLE) -> io::Result<String> {
    // SAFETY: the token handle is closed by OwnedHandle. TOKEN_USER references
    // storage inside the aligned, live buffer until the SID has been copied.
    unsafe {
        let mut h = null_mut();
        ok(OpenProcessToken(process, TOKEN_QUERY, &mut h))?;
        let token = OwnedHandle::from_raw_handle(h);
        let mut buf = [0usize; 256];
        let mut len = 0;
        ok(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut len,
        ))?;
        sid_text((*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid)
    }
}
fn sid_text(id: PSID) -> io::Result<String> {
    require(!id.is_null())?;
    // SAFETY: internal callers supply live SIDs from the OS. The returned
    // null-terminated SID remains allocated throughout UTF-16 conversion.
    unsafe {
        let mut text = null_mut();
        ok(ConvertSidToStringSidW(id, &mut text))?;
        let _owned = Allocation(text.cast());
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(text, n)).map_err(|_| deny())
    }
}
fn user() -> io::Result<String> {
    // SAFETY: the pseudo handle must not be closed.
    sid(unsafe { GetCurrentProcess() })
}
fn descriptor(directory: bool) -> io::Result<Allocation> {
    private_descriptor(if directory { "OICI" } else { "" }, "FA")
}
pub(super) fn with_job_security<T>(
    create: impl FnOnce(&SECURITY_ATTRIBUTES) -> T,
) -> io::Result<T> {
    let descriptor = private_descriptor("", "GA")?;
    Ok(create(&attributes(&descriptor)))
}
fn private_descriptor(flags: &str, access: &str) -> io::Result<Allocation> {
    let id = user()?;
    let text = wide(format!("O:{id}D:P(A;{flags};{access};;;{id})").as_ref())?;
    let mut sd = null_mut();
    // SAFETY: text is terminated, output allocated with LocalAlloc.
    unsafe {
        ok(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        ))?;
    }
    Ok(Allocation(sd))
}
fn attributes(sd: &Allocation) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    }
}
pub(crate) fn info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut meta = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: open handle, writable fixed-size metadata.
    unsafe {
        ok(GetFileInformationByHandle(file.as_raw_handle(), &mut meta))?;
    }
    require(meta.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0)?;
    Ok(meta)
}
pub fn open_path(path: &Path) -> io::Result<File> {
    check_local_drive(path)?;
    let f = File::options()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    info(&f)?;
    Ok(f)
}
pub fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    let i = info(file)?;
    let index = u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow);
    require(index != 0)?;
    Ok((i.dwVolumeSerialNumber.into(), index))
}
fn checked(path: &Path, directory: bool) -> io::Result<File> {
    let file = open_path(path)?;
    let i = info(&file)?;
    require(
        (i.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) == directory
            && (directory || i.nNumberOfLinks == 1),
    )?;
    let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
    let current = user()?;
    // SAFETY: descriptor owns the ACL, ACE and both SIDs. Only a single,
    // validated ACCESS_ALLOWED_ACE is dereferenced while it is alive.
    unsafe {
        let rc = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd,
        );
        if rc != 0 {
            return Err(Error::from_raw_os_error(rc as i32));
        }
        let _owned = Allocation(sd);
        require(
            sid_text(owner)? == current
                && !acl.is_null()
                && IsValidAcl(acl) != 0
                && (*acl).AceCount == 1,
        )?;
        let mut entry = null_mut();
        ok(GetAce(acl, 0, &mut entry))?;
        let header = &*entry.cast::<ACE_HEADER>();
        require(
            header.AceType == 0
                && header.AceFlags & 8 == 0
                && (!directory || header.AceFlags & 3 == 3),
        )?;
        let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
        require(
            (*ace).Mask == FILE_ALL_ACCESS
                && sid_text((&raw mut (*ace).SidStart).cast())? == current,
        )?;
    }
    require(file_identity(&file)? == identity(path)?)?;
    Ok(file)
}
pub fn pin_directory(path: &Path) -> io::Result<File> {
    checked(path, true)
}
pub fn check_private(path: &Path) -> io::Result<()> {
    checked(path, false).map(drop)
}
/// An elevated token can default to Administrators as owner. Specify both
/// owner and DACL at creation, just as for the containing private directory.
pub fn create_private_lock(path: &Path) -> io::Result<File> {
    check_local_drive(path)?;
    let sd = descriptor(false)?;
    let name = wide(path.as_os_str())?;
    // SAFETY: name and descriptor live through CreateFileW. CREATE_NEW cannot
    // replace an existing object. Transfer the successful handle exactly once.
    unsafe {
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes(&sd),
            CREATE_NEW,
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle))
    }
}
pub fn private_directory(path: &Path) -> io::Result<()> {
    check_local_drive(path)?;
    if let Some(parent) = path.parent() {
        open_path(parent)?;
    }
    require(path.is_absolute())?;
    if !present(path)? {
        let sd = descriptor(true)?;
        let path = wide(path.as_os_str())?;
        // SAFETY: create with the private ACL atomically, never chmod an existing object.
        unsafe {
            if let Err(e) = ok(CreateDirectoryW(path.as_ptr(), &attributes(&sd)))
                && e.kind() != ErrorKind::AlreadyExists
            {
                return Err(e);
            }
        }
    }
    check_private_directory(path)
}
pub fn run_dir(data: &Path) -> io::Result<PathBuf> {
    Ok(data.join("run"))
}
pub fn endpoint_id(path: &Path) -> io::Result<Option<(u64, u64)>> {
    let dir = path.parent().ok_or_else(deny)?;
    let pin = pin_directory(dir)?;
    file_identity(&pin).map(Some)
}
pub fn pipe_name(path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let (volume, index) = endpoint_id(path)?.ok_or_else(deny)?;
    let kind = match path.file_name().and_then(|n| n.to_str()) {
        Some("owner.sock") => "control",
        Some("ferron.sock") => "public",
        _ => return Err(deny()),
    };
    let data = path.ancestors().nth(2).ok_or_else(deny)?;
    let id = file_identity(&pin_directory(data)?)?;
    let hash = Sha256::digest(format!("{}:{id:?}:{volume}:{index}", user()?));
    Ok(format!(r"\\.\pipe\agent-hub-{}-{kind}", hex::encode(hash)))
}
pub fn server(path: &Path, first: bool) -> io::Result<NamedPipeServer> {
    let sd = descriptor(false)?;
    let mut sa = attributes(&sd);
    let name = pipe_name(path)?;
    // SAFETY: the descriptor and attributes live through synchronous CreateNamedPipeW.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut sa).cast())
    }
}
pub async fn open_client(path: &Path) -> io::Result<Client> {
    let name = pipe_name(path)?;
    loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(5)).await
            }
            other => return other,
        }
    }
}
fn peer(socket: HANDLE, server: bool) -> io::Result<(u32, PathBuf)> {
    let query = if server {
        GetNamedPipeClientProcessId
    } else {
        GetNamedPipeServerProcessId
    };
    let mut pid = 0;
    // SAFETY: pipe and process handles are live during both PID queries.
    // OpenProcess pins the process object while token and image are compared.
    unsafe {
        ok(query(socket, &mut pid))?;
        require(pid > 0)?;
        let raw = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        require(!raw.is_null())?;
        let process = OwnedHandle::from_raw_handle(raw);
        require(sid(process.as_raw_handle())? == user()?)?;
        let mut buf = vec![0u16; 32768];
        let mut length = buf.len() as u32;
        ok(QueryFullProcessImageNameW(
            raw,
            0,
            buf.as_mut_ptr(),
            &mut length,
        ))?;
        let mut after = 0;
        ok(query(socket, &mut after))?;
        require(after == pid && WaitForSingleObject(raw, 0) == WAIT_TIMEOUT && length > 0)?;
        Ok((pid, OsString::from_wide(&buf[..length as usize]).into()))
    }
}
pub fn server_peer(s: &NamedPipeServer) -> io::Result<(u32, PathBuf)> {
    peer(s.as_raw_handle(), true)
}
pub fn client_peer(s: &Client) -> io::Result<(u32, PathBuf)> {
    peer(s.as_raw_handle(), false)
}

pub struct Process(OwnedHandle);
impl Process {
    pub fn pin(pid: u32) -> io::Result<Self> {
        // SAFETY: OpenProcess returns a new owned handle on success.
        unsafe {
            let raw = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            require(!raw.is_null())?;
            Ok(Self(OwnedHandle::from_raw_handle(raw)))
        }
    }
    pub fn exited(&self) -> io::Result<bool> {
        // SAFETY: process is pinned until the caller drops the guard.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(Error::last_os_error()),
        }
    }
}

/// Only local fixed disks. Check the drive type before inspecting any path component.
/// Walk from the root, never through an existing junction, symlink or mount point.
pub fn check_local_drive(path: &Path) -> io::Result<()> {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(deny());
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err(deny());
    };
    require(letter.is_ascii_alphabetic() && parts.next() == Some(Component::RootDir))?;
    let root = [u16::from(letter), 58, 92, 0];
    // SAFETY: NUL terminated drive root lives for the query. DRIVE_FIXED = 3.
    require(unsafe { GetDriveTypeW(root.as_ptr()) } == 3)?;
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push(r"\");
    let mut missing = false;
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(deny());
        };
        require(!name.as_encoded_bytes().contains(&b':'))?;
        current.push(name);
        if !missing {
            use std::os::windows::fs::MetadataExt;
            match std::fs::symlink_metadata(&current) {
                Ok(m) => require(m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)?,
                Err(e) if e.kind() == ErrorKind::NotFound => missing = true,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_remote_and_device_names() {
        for path in [
            r"\\remote\share",
            r"\\?\UNC\remote\share",
            r"\\.\pipe\name",
            r"C:relative",
        ] {
            assert!(check_local_drive(Path::new(path)).is_err());
        }
    }
}
