//! OS-backed local IPC. No requests are written until the caller sends system.hello.
mod chain;
pub use chain::Chain;
#[cfg(unix)]
mod launch_gate;
// A fork before exec inherits every open flock, including another test's.
#[cfg(all(test, unix))]
static FORK_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(unix)]
pub use launch_gate::LaunchGate;
mod lease;
pub use lease::*;
use std::{
    io::{self, Error, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub mod process_job;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

fn deny() -> Error {
    Error::new(
        ErrorKind::PermissionDenied,
        "untrusted Agent Hub endpoint or peer",
    )
}
fn require(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(deny()) }
}
pub fn data_dir() -> io::Result<PathBuf> {
    let path = directories::ProjectDirs::from("", "", "agent-hub")
        .map(|d| d.data_dir().to_owned())
        .ok_or_else(deny)?;
    #[cfg(windows)]
    check_local_drive(&path)?;
    Ok(path)
}
pub fn identity(path: &Path) -> io::Result<(u64, u64)> {
    file_identity(&open_path(path)?)
}
#[cfg(any(target_os = "macos", all(test, unix)))]
fn mac_program(home: &Path) -> io::Result<PathBuf> {
    let relative = "Applications/agent-hub.app";
    let executable = "Contents/MacOS/agent-hub";
    let applications = home.join("Applications");
    let bundle = home.join(relative);
    if present(&applications)? {
        require(applications.symlink_metadata()?.is_dir())?;
        if present(&bundle)? {
            for dir in [
                &bundle,
                &bundle.join("Contents"),
                &bundle.join("Contents/MacOS"),
            ] {
                require(dir.symlink_metadata().map_err(|_| deny())?.is_dir())?;
            }
            let program = bundle.join(executable);
            require(program.symlink_metadata().map_err(|_| deny())?.is_file())?;
            return Ok(program);
        }
    }
    Ok(Path::new("/").join(relative).join(executable))
}

pub fn connect(data: &Path, timeout: Duration) -> io::Result<Option<Stream>> {
    #[cfg(target_os = "linux")]
    let path = PathBuf::from("/usr/bin/agent-hub");
    #[cfg(target_os = "macos")]
    let path = mac_program(directories::BaseDirs::new().ok_or_else(deny)?.home_dir())?;
    #[cfg(windows)]
    let path = directories::BaseDirs::new()
        .ok_or_else(deny)?
        .data_local_dir()
        .join(r"Programs\agent-hub\agent-hub.exe");
    connect_verified(data, &path, timeout)
}
fn runtime() -> io::Result<&'static tokio::runtime::Runtime> {
    static RT: OnceLock<io::Result<tokio::runtime::Runtime>> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .enable_time()
            .build()
    })
    .as_ref()
    .map_err(|e| Error::other(e.to_string()))
}
pub fn connect_verified(
    data: &Path,
    program: &Path,
    timeout: Duration,
) -> io::Result<Option<Stream>> {
    require(data.is_absolute() && program.is_absolute() && !timeout.is_zero())?;
    #[cfg(windows)]
    {
        check_local_drive(data)?;
        check_local_drive(program)?;
    }
    if !present(data)? {
        return Ok(None);
    }
    let profile = pin_directory(data)?;
    let absent = || {
        require(!owner_present(data)?)?;
        Ok(None)
    };
    let dir = run_dir(data)?;
    let path = dir.join("ferron.sock");
    if !present(&dir)? {
        return absent();
    }
    let run = pin_directory(&dir)?;
    let stamp = endpoint_id(&path)?;
    let Some(stamp) = stamp else { return absent() };
    let executable = std::fs::File::open(program).map_err(|_| deny())?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let addr = path.clone();
    runtime()?.spawn(async move {
        let result = tokio::time::timeout(timeout, open_client(&addr))
            .await
            .unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()));
        let _ = tx.send(result);
    });
    let socket = match rx
        .recv_timeout(timeout)
        .map_err(|_| Error::from(ErrorKind::TimedOut))?
    {
        Ok(socket) => socket,
        Err(e)
            if (cfg!(windows) && e.kind() == ErrorKind::NotFound)
                || (cfg!(unix) && e.kind() == ErrorKind::ConnectionRefused) =>
        {
            require(endpoint_id(&path)? == Some(stamp))?;
            return absent();
        }
        Err(e) => return Err(e),
    };
    let (pid, image) = client_peer(&socket)?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        verify_instance(data, pid, &executable)?;
        require(owner_present(data)?)?;
    }
    require(
        file_identity(&profile)? == file_identity(&pin_directory(data)?)?
            && file_identity(&run)? == file_identity(&pin_directory(&dir)?)?,
    )?;
    require(
        pid > 0
            && file_identity(&executable)? == identity(&image)?
            && identity(program)? == file_identity(&executable)?
            && endpoint_id(&path)? == Some(stamp),
    )?;
    Ok(Some(Stream {
        socket: Arc::new(socket),
        pending: Arc::default(),
        pid,
        read: Mutex::new(Some(timeout)),
        write: Mutex::new(Some(timeout)),
    }))
}
fn present(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
pub struct Stream {
    socket: Arc<Client>,
    pending: Arc<Mutex<Option<u8>>>,
    pid: u32,
    read: Mutex<Option<Duration>>,
    write: Mutex<Option<Duration>>,
}
fn wait<T>(limit: Option<Duration>, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let start = std::time::Instant::now();
    loop {
        match op() {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if limit.is_some_and(|t| start.elapsed() >= t) {
                    return Err(ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            result => return result,
        }
    }
}
fn set(target: &Mutex<Option<Duration>>, t: Option<Duration>) -> io::Result<()> {
    if t == Some(Duration::ZERO) {
        return Err(ErrorKind::InvalidInput.into());
    }
    *target.lock().unwrap() = t;
    Ok(())
}
impl Stream {
    pub fn peer_pid(&self) -> u32 {
        self.pid
    }
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            socket: self.socket.clone(),
            pending: self.pending.clone(),
            pid: self.pid,
            read: Mutex::new(*self.read.lock().unwrap()),
            write: Mutex::new(*self.write.lock().unwrap()),
        })
    }
    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        set(&self.read, t)
    }
    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        set(&self.write, t)
    }
    pub fn readable(&self, timeout: Duration) -> io::Result<bool> {
        match wait(Some(timeout), || {
            let mut pending = self
                .pending
                .try_lock()
                .map_err(|_| Error::from(ErrorKind::WouldBlock))?;
            if pending.is_none() {
                let mut b = [0];
                if self.socket.try_read(&mut b)? == 0 {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
                *pending = Some(b[0]);
            }
            Ok(true)
        }) {
            Err(e) if e.kind() == ErrorKind::TimedOut => Ok(false),
            result => result,
        }
    }
}
impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let timeout = *self.read.lock().unwrap();
        wait(timeout, || {
            let mut pending = self
                .pending
                .try_lock()
                .map_err(|_| Error::from(ErrorKind::WouldBlock))?;
            if let Some(byte) = pending.take() {
                b[0] = byte;
                return Ok(1);
            }
            self.socket.try_read(b)
        })
    }
}
impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let timeout = *self.write.lock().unwrap();
        wait(timeout, || self.socket.try_write(b))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn check_private_directory(path: &Path) -> io::Result<()> {
    require(path.is_absolute())?;
    pin_directory(path).map(drop)
}
#[cfg(any(windows, target_os = "macos"))]
pub fn expected_profile(data: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let dirs = directories::ProjectDirs::from("", "", "agent-hub").ok_or_else(deny)?;
    let pin = pin_directory(data)?;
    let id = file_identity(&pin)?;
    require(identity(dirs.data_dir())? == id)?;
    let mut hash = Sha256::new();
    for path in [data, dirs.config_dir()] {
        let (volume, index) = file_identity(&pin_directory(path)?)?;
        hash.update(volume.to_le_bytes());
        hash.update(index.to_le_bytes());
        let path = path.canonicalize()?;
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
    }
    hash.update(id.0.to_le_bytes());
    hash.update(id.1.to_le_bytes());
    Ok(format!("local.profile.{}", hex::encode(hash.finalize())))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    };
    #[test]
    fn mac_user_bundle_blocks_fallback_even_if_incomplete() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let relative = "Applications/agent-hub.app/Contents/MacOS/agent-hub";
        let bundle = home.path().join("Applications/agent-hub.app");
        assert_eq!(mac_program(home.path())?, Path::new("/").join(relative));
        std::fs::create_dir_all(&bundle)?;
        assert!(mac_program(home.path()).is_err());
        let program = home.path().join(relative);
        std::fs::create_dir_all(bundle.join("Contents/MacOS"))?;
        symlink("missing", &program)?;
        assert!(mac_program(home.path()).is_err());
        std::fs::remove_file(&program)?;
        std::fs::write(&program, [])?;
        assert_eq!(mac_program(home.path())?, program);
        Ok(())
    }

    #[test]
    fn permissions_and_clone_deadlines() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let data = tmp.path().canonicalize()?.join("data");
        assert!(check_private_directory(&data).is_err());
        assert!(!data.exists());
        private_directory(&data)?;
        assert!(check_private(&data).is_err());
        let link = data.join("link");
        symlink(&data, &link)?;
        assert!(check_private_directory(&link).is_err());
        let run = run_dir(&data)?;
        private_directory(&run)?;
        let socket = run.join("ferron.sock");
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        let timeout = Duration::from_millis(450);
        #[cfg(target_os = "macos")]
        let mut stream = {
            let socket = runtime()?.block_on(open_client(&socket))?;
            let (pid, _) = client_peer(&socket)?;
            Stream {
                socket: Arc::new(socket),
                pending: Arc::default(),
                pid,
                read: Mutex::new(Some(timeout)),
                write: Mutex::new(Some(timeout)),
            }
        };
        #[cfg(target_os = "linux")]
        let mut stream = connect_verified(&data, &std::env::current_exe()?, timeout)?.unwrap();
        assert_eq!(stream.peer_pid(), std::process::id());
        let (mut peer, _) = listener.accept()?;
        let mut other = stream.try_clone()?;
        let reader = std::thread::spawn(move || other.read(&mut [0]).unwrap_err().kind());
        std::thread::sleep(Duration::from_millis(70));
        let start = std::time::Instant::now();
        assert!(!stream.try_clone()?.readable(Duration::from_millis(45))?);
        assert!(start.elapsed() < Duration::from_millis(260));
        assert_eq!(reader.join().unwrap(), ErrorKind::TimedOut);
        peer.write_all(b"abc")?;
        assert!(stream.readable(timeout)?);
        let mut bytes = [0; 3];
        stream.read_exact(&mut bytes)?;
        assert_eq!(&bytes, b"abc");
        assert!(connect_verified(&data, Path::new("/bin/sh"), timeout).is_err());
        drop(listener);
        assert!(connect_verified(&data, &std::env::current_exe()?, timeout)?.is_none());
        Ok(())
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub fn config_dir() -> io::Result<PathBuf> {
    let path = directories::ProjectDirs::from("", "", "agent-hub")
        .map(|d| d.config_dir().to_owned())
        .ok_or_else(deny)?;
    #[cfg(windows)]
    check_local_drive(&path)?;
    Ok(path)
}
#[cfg(any(windows, target_os = "macos"))]
pub fn prepare_profile() -> io::Result<()> {
    for path in [data_dir()?, config_dir()?] {
        std::fs::create_dir_all(path.parent().ok_or_else(deny)?)?;
        private_directory(&path)?;
    }
    Ok(())
}
