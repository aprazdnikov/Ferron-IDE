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
        path.is_absolute()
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

#[cfg(target_os = "macos")]
pub(super) enum Stream {
    Local(hub_client::local::Stream),
    Bridge(std::os::unix::net::UnixStream),
}

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
impl std::io::Read for Stream {
    fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Local(stream) => stream.read(data),
            Self::Bridge(stream) => stream.read(data),
        }
    }
}

#[cfg(target_os = "macos")]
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
