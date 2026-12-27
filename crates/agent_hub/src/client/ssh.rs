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
    pub command: Arc<dyn Fn() -> std::process::Command + Send + Sync>,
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
        let mut connection = Connection::remote((self.command)(), self.cancelled.clone(), write)?;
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
