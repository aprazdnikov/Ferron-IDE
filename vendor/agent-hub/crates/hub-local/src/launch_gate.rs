//! Establish the process group before exec. A sleeping child cannot exec if
//! its guard failed to join, its owner died, or either acknowledgement was lost.
use std::{
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::Command,
    time::Duration,
};

pub struct LaunchGate(UnixStream);
impl LaunchGate {
    pub fn install(command: &mut Command) -> io::Result<Self> {
        let (owner, child) = UnixStream::pair()?;
        owner.set_read_timeout(Some(Duration::from_secs(3)))?;
        child.set_read_timeout(Some(Duration::from_secs(8)))?;
        // SAFETY: between fork and exec use only async-signal-safe POSIX
        // calls, stack storage and a borrowed fd. Socket timeouts are already
        // set. No allocations, locks or environment access on this path.
        unsafe {
            command.pre_exec(move || {
                let fd = child.as_raw_fd();
                let pid = libc::getpid();
                let mut byte = 0u8;
                if pid <= 1
                    || libc::setpgid(0, 0) != 0
                    || libc::write(fd, (&raw const pid).cast(), 4) != 4
                    || libc::read(fd, (&raw mut byte).cast(), 1) != 1
                    || byte != b'C'
                    || libc::write(fd, b"A".as_ptr().cast(), 1) != 1
                    || libc::read(fd, (&raw mut byte).cast(), 1) != 1
                    || byte != b'G'
                {
                    return Err(io::Error::from_raw_os_error(libc::ECANCELED));
                }
                Ok(())
            });
        }
        Ok(Self(owner))
    }

    pub fn group(&mut self) -> io::Result<i32> {
        let mut bytes = [0; 4];
        self.0.read_exact(&mut bytes)?;
        let pid = i32::from_ne_bytes(bytes);
        super::require(pid > 1)?;
        Ok(pid)
    }

    /// The guardian may arm only if the ORIGINAL pre-exec child can still
    /// answer after setpgid. A reused numeric group cannot answer this pipe.
    pub fn challenge(&mut self) -> io::Result<()> {
        self.0.write_all(b"C")?;
        let mut byte = [0];
        self.0.read_exact(&mut byte)?;
        super::require(byte == *b"A")
    }

    pub fn release(mut self) -> io::Result<()> {
        self.0.write_all(b"G")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denial_after_challenge_prevents_exec() -> io::Result<()> {
        let _fork = crate::FORK_TEST.lock().unwrap();
        let root = tempfile::tempdir()?;
        let mut command = Command::new("/bin/sh");
        command
            .current_dir(root.path())
            .args(["-c", ": > executed"]);
        let mut gate = LaunchGate::install(&mut command)?;
        let controller = std::thread::spawn(move || {
            gate.group()?;
            gate.challenge()?;
            gate.0.write_all(b"X")
        });
        let result = command.spawn();
        controller.join().unwrap()?;
        match result {
            Err(error) => assert_eq!(error.raw_os_error(), Some(libc::ECANCELED)),
            Ok(mut child) => {
                child.wait()?;
                panic!("CLI executed without its guard");
            }
        }
        assert!(!root.path().join("executed").exists());
        Ok(())
    }
}
