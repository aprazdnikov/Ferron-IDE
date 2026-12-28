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
    path: PathBuf,
    lock: File,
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
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        if present(&path)? {
            check_private(&path)?;
        }
        let lock = options.write(true).create(true).truncate(false).open(&path)?;
        lock.try_lock().map_err(|_| deny())?;
        let root = |p: PathBuf| -> io::Result<_> {
            let f = pin_directory(&p)?;
            Ok((p, f))
        };
        let instance = Self { image, path, lock, roots: [root(data)?, root(config)?] };
        instance.validate()?;
        Ok(instance)
    }
    pub fn validate(&self) -> io::Result<()> {
        for (p, f) in &self.roots {
            require(file_identity(f)? == file_identity(&pin_directory(p)?)?)?;
        }
        check_private(&self.path)?;
        require(
            file_identity(&self.lock)? == identity(&self.path)?
                && file_identity(&self.image)? == identity(&std::env::current_exe()?)?,
        )
    }
    pub fn check_peer(&self, pid: u32, image: &Path) -> io::Result<()> {
        self.validate()?;
        require(file_identity(&self.image)? == identity(image)?)?;
        verify_instance(&self.roots[0].0, pid, &self.image)
    }
}
#[cfg(any(windows, target_os = "macos"))]
impl Drop for Instance {
    fn drop(&mut self) {
        if file_identity(&self.lock).is_ok_and(|id| identity(&self.path).ok() == Some(id)) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn locked_is_not_absent_and_stale_is_not_live() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().canonicalize()?.join("profile");
        private_directory(&data)?;
        let path = data.join("agent-hub.lock");
        let mut opts = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let lock = opts.write(true).create_new(true).open(&path)?;
        lock.try_lock().unwrap();
        assert!(owner_present(&data)?);
        drop(lock);
        assert!(!owner_present(&data)?);
        Ok(())
    }
}
