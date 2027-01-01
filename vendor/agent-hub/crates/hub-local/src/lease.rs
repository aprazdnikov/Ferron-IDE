//! A second check after OS peer authentication. A pathname alone can refer
//! to a newer executable. Bind each live control process to its startup file
//! and both profile roots. Never treat a leftover file as proof of liveness.
use super::*;
#[cfg(any(windows, target_os = "macos"))]
use sha2::{Digest, Sha256};
use std::fs::{File, TryLockError};

fn locked(path: &Path) -> io::Result<bool> {
    if !present(path)? {
        return Ok(false);
    }
    check_private(path)?;
    let f = File::options().read(true).write(true).open(path)?;
    require(file_identity(&f)? == identity(path)?)?;
    match f.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}
pub fn owner_present(data: &Path) -> io::Result<bool> {
    check_private_directory(data)?;
    locked(&data.join("agent-hub.lock"))
}

#[cfg(any(windows, target_os = "macos"))]
fn claim(data: &Path, pid: u32, image: &File) -> io::Result<PathBuf> {
    let mut digest = Sha256::new();
    digest.update(expected_profile(data)?);
    digest.update(pid.to_le_bytes());
    let (v, i) = file_identity(image)?;
    digest.update(v.to_le_bytes());
    digest.update(i.to_le_bytes());
    Ok(data.join(format!("ipc-{}.lock", hex::encode(digest.finalize()))))
}

#[cfg(any(windows, target_os = "macos"))]
pub fn verify_instance(data: &Path, pid: u32, program: &File) -> io::Result<()> {
    require(locked(&claim(data, pid, program)?)?)
}

#[cfg(any(windows, target_os = "macos"))]
pub struct Instance {
    image: File,
    marker: Marker,
    roots: [(PathBuf, File); 2],
}
#[cfg(any(windows, target_os = "macos"))]
impl Instance {
    pub fn acquire() -> io::Result<Self> {
        let program = std::env::current_exe()?;
        let mut options = File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Refuse replacement while this binary is serving either channel.
            options.share_mode(1);
        }
        let image = options.read(true).open(program)?;
        let data = data_dir()?;
        let config = config_dir()?;
        let path = claim(&data, std::process::id(), &image)?;
        let marker = Marker::new(path)?;
        let root = |p: PathBuf| -> io::Result<_> {
            let f = pin_directory(&p)?;
            Ok((p, f))
        };
        let instance = Self {
            image,
            marker,
            roots: [root(data)?, root(config)?],
        };
        instance.validate()?;
        Ok(instance)
    }
    pub fn validate(&self) -> io::Result<()> {
        for (p, f) in &self.roots {
            require(file_identity(f)? == file_identity(&pin_directory(p)?)?)?;
        }
        check_private(&self.marker.path)?;
        require(
            file_identity(&self.marker.lock)? == identity(&self.marker.path)?
                && file_identity(&self.image)? == identity(&std::env::current_exe()?)?,
        )
    }
    pub fn check_peer(&self, pid: u32, image: &Path) -> io::Result<()> {
        self.validate()?;
        require(file_identity(&self.image)? == identity(image)?)?;
        verify_instance(&self.roots[0].0, pid, &self.image)
    }
}
#[cfg(any(test, windows, target_os = "macos"))]
struct Marker {
    path: PathBuf,
    lock: File,
    created: bool,
}
#[cfg(any(test, windows, target_os = "macos"))]
impl Marker {
    fn new(path: PathBuf) -> io::Result<Self> {
        let mut options = File::options();
        options.write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        let opened = create_private_lock(&path);
        #[cfg(unix)]
        let opened = options.create_new(true).open(&path);
        let (lock, created) = match opened {
            Ok(f) => (f, true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                check_private(&path)?;
                (options.create_new(false).open(&path)?, false)
            }
            Err(e) => return Err(e),
        };
        lock.try_lock().map_err(|_| deny())?;
        let marker = Self {
            path,
            lock,
            created,
        };
        check_private(&marker.path)?;
        require(file_identity(&marker.lock)? == identity(&marker.path)?)?;
        Ok(marker)
    }
}
#[cfg(any(test, windows, target_os = "macos"))]
impl Drop for Marker {
    fn drop(&mut self) {
        if self.created
            && check_private(&self.path).is_ok()
            && file_identity(&self.lock).is_ok_and(|id| identity(&self.path).ok() == Some(id))
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_removes_only_its_own_name() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().canonicalize()?.join("profile");
        std::thread::scope(|scope| {
            let first = scope.spawn(|| private_directory(&data));
            private_directory(&data)?;
            first.join().unwrap()
        })?;
        let path = data.join("ipc-test.lock");
        let marker = Marker::new(path.clone())?;
        assert!(Marker::new(path.clone()).is_err());
        assert!(locked(&path)?);
        drop(marker);
        assert!(!path.try_exists()?);
        let old = Marker::new(path.clone())?;
        std::fs::rename(&path, data.join("previous"))?;
        let replacement = Marker::new(path.clone())?;
        drop(old);
        assert!(locked(&path)?);
        drop(replacement);
        Ok(())
    }

    #[test]
    fn locked_is_not_absent_and_stale_is_not_live() -> io::Result<()> {
        #[cfg(unix)]
        let _fork = crate::FORK_TEST.lock().unwrap();
        let temp = tempfile::tempdir()?;
        let data = temp.path().canonicalize()?.join("profile");
        private_directory(&data)?;
        let path = data.join("agent-hub.lock");
        #[cfg(windows)]
        let lock = create_private_lock(&path)?;
        #[cfg(unix)]
        let lock = {
            use std::os::unix::fs::OpenOptionsExt;
            File::options()
                .mode(0o600)
                .write(true)
                .create_new(true)
                .open(&path)?
        };
        lock.try_lock().unwrap();
        assert!(owner_present(&data)?);
        drop(lock);
        assert!(!owner_present(&data)?);
        Ok(())
    }
}
