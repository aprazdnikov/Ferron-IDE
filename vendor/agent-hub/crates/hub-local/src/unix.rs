use super::*;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
pub type Client = tokio::net::UnixStream;
pub fn uid() -> u32 {
    // SAFETY: geteuid has no input or preconditions.
    unsafe { libc::geteuid() }
}
pub fn open_path(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}
pub fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}
pub fn private_directory(path: &Path) -> io::Result<()> {
    require(path.is_absolute())?;
    if !present(path)?
        && let Err(e) = fs::DirBuilder::new().mode(0o700).create(path)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    directory(path)
}
fn directory(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    require(
        m.is_dir() && m.uid() == uid() && m.mode() & 0o777 == 0o700 && path.canonicalize()? == path,
    )
}
pub fn check_private(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    require(
        m.is_file()
            && m.uid() == uid()
            && m.nlink() == 1
            && m.mode() & 0o077 == 0
            && path.canonicalize()? == path,
    )
}
pub fn run_dir(data: &Path) -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    if data.as_os_str().as_encoded_bytes().len() + 18 >= 104 {
        use sha2::{Digest, Sha256};
        let key = Sha256::digest(format!("{:?}", identity(data)?));
        return Ok(PathBuf::from(format!(
            "/private/tmp/ah-{}-{}",
            uid(),
            hex::encode(&key[..24])
        )));
    }
    Ok(data.join("run"))
}
pub fn endpoint_id(path: &Path) -> io::Result<Option<(u64, u64)>> {
    directory(path.parent().ok_or_else(deny)?)?;
    if !present(path)? {
        return Ok(None);
    }
    let m = fs::symlink_metadata(path)?;
    require(
        m.file_type().is_socket()
            && m.nlink() == 1
            && m.uid() == uid()
            && m.mode() & 0o777 == 0o600,
    )?;
    Ok(Some((m.dev(), m.ino())))
}
pub async fn open_client(path: &Path) -> io::Result<Client> {
    Client::connect(path).await
}
#[cfg(target_os = "linux")]
pub fn client_peer(stream: &Client) -> io::Result<(u32, PathBuf)> {
    let cred = stream.peer_cred()?;
    require(cred.uid() == uid())?;
    let pid = cred
        .pid()
        .and_then(|p| u32::try_from(p).ok())
        .ok_or_else(deny)?;
    Ok((pid, fs::read_link(format!("/proc/{pid}/exe"))?))
}
#[cfg(target_os = "macos")]
pub fn client_peer(stream: &Client) -> io::Result<(u32, PathBuf)> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStringExt};
    #[repr(C)]
    struct AuditToken([u32; 8]);
    unsafe extern "C" {
        fn proc_pidpath_audittoken(
            token: *const AuditToken,
            path: *mut libc::c_void,
            size: u32,
        ) -> i32;
    }
    let mut token = AuditToken([0; 8]);
    let mut len = size_of::<AuditToken>() as libc::socklen_t;
    let cred = stream.peer_cred()?;
    // SAFETY: descriptor remains borrowed, token and length are writable and sized to the ABI.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            (&raw mut token).cast(),
            &mut len,
        )
    };
    require(
        rc == 0
            && len as usize == size_of::<AuditToken>()
            && token.0[1] == uid()
            && cred.uid() == uid()
            && token.0[5] > 0
            && cred.pid() == Some(token.0[5] as i32),
    )?;
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: kernel-issued token includes pidversion; buffer length is the actual allocation.
    let count =
        unsafe { proc_pidpath_audittoken(&token, path.as_mut_ptr().cast(), path.len() as u32) };
    require(count > 0 && (count as usize) < path.len())?;
    path.truncate(path.iter().position(|b| *b == 0).ok_or_else(deny)?);
    Ok((token.0[5], std::ffi::OsString::from_vec(path).into()))
}
pub fn pin_directory(path: &Path) -> io::Result<File> {
    let file = open_path(path)?;
    directory(path)?;
    require(file_identity(&file)? == identity(path)?)?;
    Ok(file)
}
