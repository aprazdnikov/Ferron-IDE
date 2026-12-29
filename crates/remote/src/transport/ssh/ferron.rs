#[cfg(target_os = "linux")]
use super::{
    Arc, AsyncApp, RelPath, RemoteArch, RemoteClientDelegate, RemoteOs, SshRemoteConnection,
    Version, fs, remote_server_dir_relative,
};
#[cfg(target_os = "linux")]
use crate::remote_client::RemoteConnection as _;
#[cfg(target_os = "linux")]
use anyhow::Context as _;
use anyhow::Result;

#[cfg(target_os = "linux")]
impl SshRemoteConnection {
    pub(super) async fn ferron_server(
        &self,
        delegate: &Arc<dyn RemoteClientDelegate>,
        version: &Version,
        cx: &mut AsyncApp,
    ) -> Result<Option<Arc<RelPath>>> {
        if !matches!(self.ssh_platform.os, RemoteOs::Linux)
            || !matches!(self.ssh_platform.arch, RemoteArch::X86_64)
        {
            return Ok(None);
        }
        let Some(release) = option_env!("RELEASE_VERSION") else {
            return Ok(None);
        };
        let archive = std::env::current_exe()?.with_file_name("ferron-remote-server.gz");
        if !fs::metadata(&archive)
            .await
            .is_ok_and(|info| info.is_file())
        {
            return Ok(None);
        }

        // Keep Ferron builds distinct from Zed even when both share a core version.
        let name = format!("ferron-remote-server-{release}-linux-x86_64");
        let target = remote_server_dir_relative().join(RelPath::from_unix_str(&name)?);
        let program = target.display(self.path_style());
        let responds = async || {
            self.socket
                .run_command(self.ssh_shell_kind, &program, &["version"], false)
                .await
                .is_ok_and(|output| compatible_version(output.trim(), version))
        };
        if !responds().await {
            let temporary = format!("{name}-{}.gz", std::process::id());
            let path = remote_server_dir_relative().join(RelPath::from_unix_str(&temporary)?);
            self.upload_local_server_binary(&archive, &path, delegate, cx)
                .await?;
            self.extract_server_binary(&target, &path, delegate, cx)
                .await?;
            // Older hosts can lack the glibc used for the native Linux package.
            responds()
                .await
                .then_some(())
                .context("incompatible Ferron remote server")?;
        }
        Ok(Some(target.into()))
    }
}

// AppVersion includes the channel as build metadata, while the server prints
// the core version directly from Cargo.toml.
#[cfg(target_os = "linux")]
fn compatible_version(output: &str, version: &Version) -> bool {
    Version::parse(output).is_ok_and(|server| server.cmp_precedence(version).is_eq())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_host_key_and_changed_control_socket_are_rejected() -> Result<()> {
        use std::os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener,
        };
        let key = format!(
            "debug1: sshconnect.c:verify_host_key(): Server host key: ssh-ed25519 SHA256:{}",
            "a".repeat(43)
        );
        let known = "debug1: sshconnect.c:check_host_key(): Host 'test' is known and matches the ED25519 host key.";
        assert!(verified_key(&format!("{key}\n{known}")).is_some());
        assert!(verified_key(&format!("{key}\n{key}\n{known}")).is_none());
        assert!(verified_key(&format!("{key}\n{known}\n{known}")).is_none());
        assert!(verified_key(&key).is_none());
        let root = tempfile::tempdir()?;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
        let socket = root.path().join("master");
        let _listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        let owner = HubSsh {
            host: "host".into(),
            address: "127.0.0.1".into(),
            user: "tester".into(),
            port: 22,
            fingerprint: format!("SHA256:{}", "a".repeat(43)),
            identity: socket_identity(&socket).ok_or_else(|| anyhow::anyhow!("missing socket"))?,
            socket: socket.clone(),
        };
        let bridge = owner.bridge()?;
        for flag in [
            "-a",
            "-oForwardAgent=no",
            "-oProxyCommand=/bin/false",
            "-oStrictHostKeyChecking=yes",
        ] {
            assert!(bridge.get_args().any(|arg| arg == flag));
        }
        let moved = root.path().join("old");
        std::fs::rename(&socket, &moved)?;
        symlink(&moved, &socket)?;
        assert!(owner.bridge().is_err());
        std::fs::remove_file(&socket)?;
        let _replacement = UnixListener::bind(&socket)?;
        assert!(owner.bridge().is_err());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ssh_version_ignores_only_build_metadata() -> Result<()> {
        let version = Version::parse("1.33.0+stable")?;
        assert!(compatible_version("1.33.0", &version));
        assert!(!compatible_version("1.33.0-rc.1", &version));
        assert!(!compatible_version("1.32.0", &version));
        assert!(!compatible_version("", &version));
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct HubSsh {
    host: String,
    address: String,
    port: u16,
    user: String,
    fingerprint: String,
    socket: std::path::PathBuf,
    identity: SocketIdentity,
}

impl HubSsh {
    pub fn machine(&self) -> String {
        format!(
            "ssh://{}@{}:{} ({})",
            self.user, self.address, self.port, self.host
        )
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(super) async fn verified(
        socket: &super::SshSocket,
        master: &mut super::MasterProcess,
    ) -> Option<Self> {
        use futures::{AsyncReadExt, FutureExt};
        let options = &socket.connection_options;
        let identity = socket_identity(&socket.socket_path)?;

        let stderr = master.as_mut().stderr.as_mut()?;
        let mut buffer = [0; 8192];
        let count = stderr.read(&mut buffer).now_or_never()?.ok()?;
        if count == buffer.len() {
            return None;
        }
        let log = std::str::from_utf8(buffer.get(..count)?).ok()?;
        let fingerprint = verified_key(log)?;
        let mut logins = log
            .lines()
            .filter(|line| line.starts_with("debug1: sshconnect.c:ssh_login():"))
            .filter_map(|line| line.split_once("): Authenticating to "));
        let (_, login) = logins.next()?;
        let (endpoint, user) = login.strip_suffix('\'')?.split_once(" as '")?;
        let (address, port) = endpoint.rsplit_once(':').unwrap_or((endpoint, "22"));
        let port = port.parse().ok()?;
        if logins.next().is_some()
            || user.is_empty()
            || options
                .username
                .as_ref()
                .is_some_and(|expected| expected != user)
            || options.port.is_some_and(|expected| expected != port)
        {
            return None;
        }
        let user = user.to_owned();
        Some(Self {
            host: options.host.to_string(),
            port,
            address: address.into(),
            user,
            fingerprint,
            socket: socket.socket_path.clone(),
            identity,
        })
    }

    pub(super) fn is_current(&self) -> bool {
        socket_identity(&self.socket).as_ref() == Some(&self.identity)
    }

    pub fn bridge(&self) -> Result<std::process::Command> {
        anyhow::ensure!(self.is_current(), "SSH control socket changed");
        // With a dead multiplex socket OpenSSH normally opens a new connection.
        // Fail closed instead, even if an agent or another host key is available.
        let mut command = std::process::Command::new("/usr/bin/ssh");
        command
            .args([
                "-F",
                "/dev/null",
                "-T",
                "-a",
                "-x",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oForwardAgent=no",
                "-oProxyCommand=/bin/false",
                "-oClearAllForwardings=yes",
                "-S",
            ])
            .arg(&self.socket)
            .args([
                "-p",
                &self.port.to_string(),
                "-l",
                &self.user,
                "--",
                &self.host,
                "agent-hub --stdio-bridge",
            ])
            .env_remove("SSH_AUTH_SOCK");
        Ok(command)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SocketIdentity {
    device: u64,
    inode: u64,
    changed: (i64, i64),
}

fn socket_identity(path: &std::path::Path) -> Option<SocketIdentity> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let parent = path.parent()?.symlink_metadata().ok()?;
    let socket = path.symlink_metadata().ok()?;
    (parent.is_dir()
        && parent.uid() == rustix::process::geteuid().as_raw()
        && parent.mode() & 0o077 == 0
        && socket.file_type().is_socket()
        && socket.uid() == parent.uid()
        && socket.mode() & 0o022 == 0)
        .then(|| SocketIdentity {
            device: socket.dev(),
            inode: socket.ino(),
            changed: (socket.ctime(), socket.ctime_nsec()),
        })
}

fn verified_key(log: &str) -> Option<String> {
    let mut keys = log
        .lines()
        .filter(|line| line.starts_with("debug1: sshconnect.c:verify_host_key():"))
        .filter_map(|line| line.split_once("): Server host key: "));
    let (_, key) = keys.next()?;
    let (_, fingerprint) = key.split_once(' ')?;
    let digest = fingerprint.strip_prefix("SHA256:")?;
    (keys.next().is_none()
        && digest.len() == 43
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'+'))
        && log
            .lines()
            .filter(|line| {
                line.starts_with("debug1: sshconnect.c:check_host_key():")
                    && line.contains(" is known and matches the ")
                    && line.ends_with(" host key.")
            })
            .count()
            == 1)
        .then(|| fingerprint.to_owned())
}
