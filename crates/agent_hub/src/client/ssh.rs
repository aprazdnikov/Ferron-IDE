use super::connection::Connection;
use crate::{Selection, memory::Directory};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone)]
pub(super) enum Location {
    Disk(Directory),
    Host(PathBuf, String),
}

impl Location {
    pub fn capture(path: &Path) -> Result<Self> {
        Ok(Self::Disk(Directory::capture(path)?))
    }
    pub fn matches(&self, path: &Path) -> bool {
        match self {
            Self::Disk(pin) => pin.matches(path),
            Self::Host(root, _) => root == path,
        }
    }
    pub fn same_directory(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Disk(a), Self::Disk(b)) => a.same_directory(b),
            (Self::Host(a, x), Self::Host(b, y)) => a == b && x == y,
            _ => false,
        }
    }
}

pub(super) type Notify = Arc<dyn Fn(&str, &[String]) + Send + Sync>;

#[derive(Clone)]
pub(super) struct Link {
    pub selection: Selection,
    pub profile: String,
    pub command: Arc<dyn Fn() -> Result<std::process::Command> + Send + Sync>,
    pub cancelled: Arc<AtomicBool>,
    pub notify: Notify,
}

impl Link {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.cancelled.load(Ordering::Acquire),
            "SSH access expired"
        );
        Ok(())
    }
    pub fn identity(&self) -> String {
        format!(
            "{} {} {}",
            self.selection.machine, self.selection.profile, self.profile
        )
    }
    pub fn open(&self, write: bool) -> Result<Connection> {
        self.validate()?;
        let mut connection = Connection::remote((self.command)()?, self.cancelled.clone(), write)?;
        ensure!(
            connection.welcome().capabilities.contains(&self.profile),
            "SSH profile changed"
        );
        connection.notify = Some(self.notify.clone());
        self.validate()?;
        Ok(connection)
    }
}

pub(super) struct Pending(Option<Notify>, String);
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(notify) = &self.0 {
            notify(&self.1, &[]);
        }
    }
}
impl Connection {
    pub(super) fn pending(&self, id: &str, actions: &[String]) -> Result<Pending> {
        if let Some(notify) = &self.notify {
            ensure!(valid_request(id), "Invalid SSH request");
            notify(id, actions);
        }
        Ok(Pending(self.notify.clone(), id.into()))
    }
}

pub(super) fn valid_request(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn checked_path(path: &Path) -> Result<&str> {
    let value = path.to_str().context("Invalid SSH path")?;
    ensure!(
        value.starts_with('/')
            && !value.contains('\\')
            && !value.chars().any(char::is_control)
            && !value
                .split('/')
                .skip(1)
                .any(|p| matches!(p, "" | "." | "..")),
        "Invalid SSH path"
    );
    Ok(value)
}

pub(super) fn remote_profile(welcome: &hub_protocol::Welcome) -> Result<&str> {
    let caps = &welcome.capabilities;
    let mut profiles = caps
        .iter()
        .filter(|name| name.starts_with("remote.profile."));
    let id = profiles.next().context("Missing SSH identity")?;
    ensure!(
        welcome.version == "1.9"
            && caps.iter().any(|name| name == "remote")
            && !caps.iter().any(|name| name.starts_with("local.profile.")
                || matches!(name.as_str(), "acp" | "mcp" | "desktop.open"))
            && profiles.next().is_none()
            && id.strip_prefix("remote.profile.").is_some_and(|value| {
                value.len() == 64
                    && value
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            }),
        "Invalid SSH identity"
    );
    Ok(id)
}

#[cfg(any(target_os = "macos", windows))]
pub(super) enum Stream {
    Local(hub_client::local::Stream),
    #[cfg(windows)]
    Bridge(pipes::Pipes),
    #[cfg(unix)]
    Bridge(std::os::unix::net::UnixStream),
}

#[cfg(any(target_os = "macos", windows))]
impl Stream {
    pub fn peer_pid(&self) -> u32 {
        match self {
            Self::Local(stream) => stream.peer_pid(),
            Self::Bridge(_) => 0,
        }
    }

    pub fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Local(stream) => stream.try_clone().map(Self::Local),
            Self::Bridge(stream) => stream.try_clone().map(Self::Bridge),
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> std::io::Result<()> {
        match self {
            Self::Local(stream) => stream.set_read_timeout(timeout),
            Self::Bridge(stream) => stream.set_read_timeout(timeout),
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> std::io::Result<()> {
        match self {
            Self::Local(stream) => stream.set_write_timeout(timeout),
            Self::Bridge(stream) => stream.set_write_timeout(timeout),
        }
    }

    pub fn readable(&self, timeout: std::time::Duration) -> std::io::Result<bool> {
        match self {
            Self::Local(stream) => stream.readable(timeout),
            #[cfg(windows)]
            Self::Bridge(stream) => stream.readable(timeout),
            #[cfg(unix)]
            Self::Bridge(stream) => {
                use rustix::event::{PollFd, PollFlags, poll};
                let mut sockets = [PollFd::new(stream, PollFlags::IN)];
                let timeout = timeout
                    .try_into()
                    .map_err(|_| std::io::ErrorKind::InvalidInput)?;
                Ok(poll(&mut sockets, Some(&timeout))? != 0)
            }
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
impl std::io::Read for Stream {
    fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Local(stream) => stream.read(data),
            Self::Bridge(stream) => stream.read(data),
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
impl std::io::Write for Stream {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Local(stream) => stream.write(data),
            Self::Bridge(stream) => stream.write(data),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Local(stream) => stream.flush(),
            Self::Bridge(stream) => stream.flush(),
        }
    }
}

#[cfg(any(windows, all(test, target_os = "linux")))]
mod pipes {
    use std::{
        io::{self, Read, Write},
        sync::{Arc, Mutex, mpsc},
        time::Duration,
    };

    type Packet = (Vec<u8>, mpsc::SyncSender<io::Result<()>>);
    struct Input {
        receiver: mpsc::Receiver<Vec<u8>>,
        bytes: io::Cursor<Vec<u8>>,
    }

    pub(in crate::client) struct Pipes {
        input: Arc<Mutex<Input>>,
        output: mpsc::SyncSender<Packet>,
        read_timeout: Mutex<Duration>,
        write_timeout: Mutex<Duration>,
    }

    impl Pipes {
        pub(super) fn new(
            mut reader: impl Read + Send + 'static,
            mut writer: impl Write + Send + 'static,
        ) -> io::Result<Self> {
            let (send, receiver) = mpsc::sync_channel(2);
            let (output, requests) = mpsc::sync_channel::<Packet>(1);
            std::thread::Builder::new().spawn(move || {
                let mut bytes = [0; 8192];
                while let Ok(size) = reader.read(&mut bytes) {
                    if size == 0 || send.send(bytes[..size].to_vec()).is_err() {
                        break;
                    }
                }
            })?;
            std::thread::Builder::new().spawn(move || {
                for (bytes, ack) in requests {
                    let result = writer.write_all(&bytes).and_then(|()| writer.flush());
                    let failed = result.is_err();
                    if ack.send(result).is_err() || failed {
                        break;
                    }
                }
            })?;
            Ok(Self {
                input: Arc::new(Mutex::new(Input {
                    receiver,
                    bytes: io::Cursor::default(),
                })),
                output,
                read_timeout: Mutex::new(Duration::from_secs(5)),
                write_timeout: Mutex::new(Duration::from_secs(5)),
            })
        }
        pub(super) fn try_clone(&self) -> io::Result<Self> {
            Ok(Self {
                input: self.input.clone(),
                output: self.output.clone(),
                read_timeout: Mutex::new(
                    *self
                        .read_timeout
                        .lock()
                        .map_err(|_| io::ErrorKind::BrokenPipe)?,
                ),
                write_timeout: Mutex::new(
                    *self
                        .write_timeout
                        .lock()
                        .map_err(|_| io::ErrorKind::BrokenPipe)?,
                ),
            })
        }
        pub(super) fn set_read_timeout(&self, value: Option<Duration>) -> io::Result<()> {
            *self
                .read_timeout
                .lock()
                .map_err(|_| io::ErrorKind::BrokenPipe)? = value.unwrap_or(Duration::from_secs(5));
            Ok(())
        }
        pub(super) fn set_write_timeout(&self, value: Option<Duration>) -> io::Result<()> {
            *self
                .write_timeout
                .lock()
                .map_err(|_| io::ErrorKind::BrokenPipe)? = value.unwrap_or(Duration::from_secs(5));
            Ok(())
        }
        pub(super) fn readable(&self, timeout: Duration) -> io::Result<bool> {
            let mut input = self.input.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
            if input.bytes.position() < input.bytes.get_ref().len() as u64 {
                return Ok(true);
            }
            match input.receiver.recv_timeout(timeout) {
                Ok(bytes) => {
                    input.bytes = io::Cursor::new(bytes);
                    Ok(true)
                }
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(false),
                Err(_) => Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
    }
    impl Read for Pipes {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            if bytes.is_empty() {
                return Ok(0);
            }
            if !self.readable(
                *self
                    .read_timeout
                    .lock()
                    .map_err(|_| io::ErrorKind::BrokenPipe)?,
            )? {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.input
                .lock()
                .map_err(|_| io::ErrorKind::BrokenPipe)?
                .bytes
                .read(bytes)
        }
    }
    impl Write for Pipes {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let (send, ack) = mpsc::sync_channel(1);
            self.output
                .try_send((bytes.to_vec(), send))
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            ack.recv_timeout(
                *self
                    .write_timeout
                    .lock()
                    .map_err(|_| io::ErrorKind::BrokenPipe)?,
            )
            .map_err(|_| io::ErrorKind::TimedOut)??;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(test)]
    #[test]
    fn cloned_pipe_preserves_prefetched_data_and_reports_disconnect() -> io::Result<()> {
        let mut channel = Pipes::new(&b"abc"[..], io::sink())?;
        let mut events = channel.try_clone()?;
        events.set_read_timeout(Some(Duration::from_secs(1)))?;
        channel.set_write_timeout(Some(Duration::from_secs(1)))?;
        channel.write_all(b"hello")?;
        assert!(events.readable(Duration::from_secs(1))?);
        let mut bytes = [0; 3];
        events.read_exact(&mut bytes)?;
        assert_eq!(&bytes, b"abc");
        assert!(channel.readable(Duration::from_secs(1)).is_err());
        Ok(())
    }
}

#[cfg(windows)]
pub(super) fn bridge(child: &mut std::process::Child) -> Result<Stream> {
    Ok(Stream::Bridge(pipes::Pipes::new(
        child.stdout.take().context("Missing SSH output")?,
        child.stdin.take().context("Missing SSH input")?,
    )?))
}
