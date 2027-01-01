//! Keep every component open. Windows denies delete sharing, and executable
//! files also deny write sharing. Unix resolves each name from its parent fd.
use super::{deny, file_identity, identity, require};
use std::{
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub struct Chain {
    parents: Vec<(PathBuf, File)>,
    path: PathBuf,
    leaf: File,
    #[cfg(target_os = "macos")]
    program: bool,
    #[cfg(windows)]
    source: bool,
}
impl Chain {
    pub fn open(path: &Path, directory: bool) -> io::Result<Self> {
        Self::resolve(path, directory, !directory)
    }
    pub fn source(path: &Path) -> io::Result<Self> {
        Self::resolve(path, false, false)
    }
    fn resolve(path: &Path, directory: bool, program: bool) -> io::Result<Self> {
        require(
            path.is_absolute()
                && !path
                    .components()
                    .any(|c| matches!(c, Component::ParentDir | Component::CurDir)),
        )?;
        #[cfg(windows)]
        super::check_local_drive(path)?;
        let mut names = path
            .ancestors()
            .filter(|p| p.is_absolute())
            .collect::<Vec<_>>();
        let mut parents = Vec::new();
        let mut parent = None;
        while let Some(p) = names.pop() {
            let last = names.is_empty();
            let dir = !last || directory;
            let file = open(p, parent, dir)?;
            let meta = file.metadata()?;
            require(if dir { meta.is_dir() } else { meta.is_file() })?;
            #[cfg(unix)]
            if program {
                use std::os::unix::fs::MetadataExt;
                require(meta.uid() == 0 && meta.mode() & 0o022 == 0 && meta.mode() & 0o111 != 0)?;
                if super::uid() != 0 {
                    use std::os::fd::AsRawFd;
                    if dir {
                        require(
                            // SAFETY: the directory descriptor is held and the literal is NUL terminated.
                            unsafe {
                                libc::faccessat(file.as_raw_fd(), c".".as_ptr(), libc::W_OK, 0)
                            } != 0,
                        )?;
                    }
                }
            }
            #[cfg(windows)]
            if program && last {
                require(p.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe")))?;
            }
            require(file_identity(&file)? == identity(p)?)?;
            if last {
                let chain = Self {
                    parents,
                    path: path.to_owned(),
                    leaf: file,
                    #[cfg(target_os = "macos")]
                    program,
                    #[cfg(windows)]
                    source: !dir && !program,
                };
                chain.check()?;
                return Ok(chain);
            }
            parents.push((p.to_owned(), file));
            parent = parents.last().map(|(_, f)| f);
        }
        Err(deny())
    }
    pub fn check(&self) -> io::Result<()> {
        #[cfg(windows)]
        if self.source {
            require(super::windows::info(&self.leaf)?.nNumberOfLinks == 1)?;
        }
        #[cfg(target_os = "macos")]
        if self.program {
            use std::os::unix::fs::MetadataExt;
            require(super::uid() != 0)?;
            for file in self.parents.iter().map(|(_, f)| f).chain([&self.leaf]) {
                let meta = file.metadata()?;
                require(meta.uid() == 0 && meta.mode() & 0o022 == 0 && meta.mode() & 0o111 != 0)?;
                check_acl(file)?;
            }
        }
        for (path, file) in &self.parents {
            require(file_identity(file)? == identity(path)?)?;
        }
        require(file_identity(&self.leaf)? == identity(&self.path)?)
    }
    pub fn file(&self) -> &File {
        &self.leaf
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    #[cfg(unix)]
    pub fn set_cwd(&self, command: &mut std::process::Command) -> io::Result<()> {
        use std::os::{fd::AsRawFd, unix::process::CommandExt};
        self.check()?;
        require(self.leaf.metadata()?.is_dir())?;
        let dir = self.leaf.try_clone()?;
        // SAFETY: the closure owns the fd until exec and only invokes the
        // async-signal-safe fchdir and reads errno in the child.
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(dir.as_raw_fd()) == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
        Ok(())
    }
}
#[cfg(unix)]
fn open(path: &Path, parent: Option<&File>, dir: bool) -> io::Result<File> {
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd},
    };
    let Some(parent) = parent else {
        return File::open("/");
    };
    let name = CString::new(path.file_name().ok_or_else(deny)?.as_encoded_bytes())?;
    let flags = libc::O_RDONLY
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | if dir { libc::O_DIRECTORY } else { 0 };
    // SAFETY: parent and terminated single-component name are live for openat.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new descriptor transferred exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}
#[cfg(windows)]
fn open(path: &Path, _parent: Option<&File>, dir: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::*;
    let mut opts = File::options();
    opts.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    if dir {
        // Attribute-only opens do not participate in Windows share checks.
        opts.access_mode(FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    } else {
        opts.read(true).share_mode(FILE_SHARE_READ);
    }
    opts.open(path)
}

/// Darwin extended ACLs may grant write, rename or ownership rights even on
/// a root-owned 0755 file. Read every ACE from the original open descriptor.
#[cfg(target_os = "macos")]
fn check_acl(file: &File) -> io::Result<()> {
    use std::{ffi::c_void, os::fd::AsRawFd};
    type Acl = *mut c_void;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: i32, kind: i32) -> Acl;
        fn acl_get_entry(acl: Acl, index: i32, entry: *mut Acl) -> i32;
        fn acl_get_tag_type(entry: Acl, tag: *mut i32) -> i32;
        fn acl_get_permset_mask_np(entry: Acl, mask: *mut u64) -> i32;
        fn acl_free(acl: Acl) -> i32;
    }
    const EXTENDED: i32 = 0x100;
    const ALLOW: i32 = 1;
    const DENY: i32 = 2;
    // sys/acl.h: read, execute, read attributes, xattrs and security.
    const READ_ONLY: u64 = (1 << 1) | (1 << 3) | (1 << 7) | (1 << 9) | (1 << 11);
    // SAFETY: the live fd is borrowed and libSystem owns the returned ACL until acl_free.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), EXTENDED) };
    if acl.is_null() {
        return require(io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT));
    }
    let result = (|| {
        for index in 0..=128 {
            let mut entry = std::ptr::null_mut();
            // SAFETY: entry is an output pointer. Its lifetime is bounded by the ACL.
            if unsafe { acl_get_entry(acl, index, &mut entry) } != 0 {
                // Darwin returns EINVAL when the index is past the last ACE.
                return require(io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL));
            }
            require(!entry.is_null())?;
            let mut tag = 0;
            let mut mask = 0;
            // SAFETY: both buffers match sys/acl.h; the entry is live until acl_free.
            unsafe {
                require(acl_get_tag_type(entry, &mut tag) == 0)?;
                require(acl_get_permset_mask_np(entry, &mut mask) == 0)?;
            }
            require(tag == DENY || (tag == ALLOW && mask & !READ_ONLY == 0))?;
        }
        Err(deny())
    })();
    // SAFETY: exactly one free of the non-null ACL after the last entry use.
    require(unsafe { acl_free(acl) } == 0)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_acl_change_on_a_pinned_descriptor_is_detected() -> io::Result<()> {
        let _fork = crate::FORK_TEST.lock().unwrap();
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("cli");
        let file = File::create_new(&path)?;
        check_acl(&file)?;
        // A read-only grant must not mask a later grant of write access.
        for rule in ["everyone allow read", "everyone allow write"] {
            let status = std::process::Command::new("/bin/chmod")
                .args(["+a", rule])
                .arg(&path)
                .status()?;
            assert!(status.success());
            assert_eq!(check_acl(&file).is_ok(), rule == "everyone allow read");
        }
        Ok(())
    }
    #[cfg(windows)]
    #[test]
    fn source_rejects_another_link_to_the_same_file() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("source");
        std::fs::write(&path, "source")?;
        drop(Chain::source(&path)?);
        std::fs::hard_link(&path, temp.path().join("alias"))?;
        assert!(Chain::source(&path).is_err());
        Ok(())
    }
    #[test]
    fn component_exchange_is_blocked_or_detected() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let sub = root.join("project");
        std::fs::create_dir(&sub)?;
        let pin = Chain::open(&sub, true)?;
        let moved = root.join("old");
        #[cfg(windows)]
        {
            assert!(std::fs::rename(&sub, &moved).is_err());
            pin.check()?;
            drop(pin);
            std::fs::rename(&sub, &moved)?;
            let child = moved.join("child");
            std::fs::create_dir(&child)?;
            let nested = Chain::open(&child, true)?;
            assert!(std::fs::rename(&moved, &sub).is_err());
            nested.check()?;
            drop(nested);
            std::fs::rename(&moved, &sub)?;
        }
        #[cfg(unix)]
        {
            let _fork = crate::FORK_TEST.lock().unwrap();
            let mut command = std::process::Command::new("/bin/pwd");
            pin.set_cwd(&mut command)?;
            std::fs::rename(&sub, &moved)?;
            std::fs::create_dir(&sub)?;
            assert!(pin.check().is_err());
            let out = command.output()?;
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                moved.to_string_lossy()
            );
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&moved, &alias)?;
            assert!(Chain::open(&alias, true).is_err());
        }
        Ok(())
    }
}
