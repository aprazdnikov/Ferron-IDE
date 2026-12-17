use super::{
    Arc, AsyncApp, RelPath, RemoteArch, RemoteClientDelegate, RemoteOs, Result,
    SshRemoteConnection, Version, fs, remote_server_dir_relative,
};
use crate::remote_client::RemoteConnection as _;
use anyhow::Context as _;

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
fn compatible_version(output: &str, version: &Version) -> bool {
    Version::parse(output).is_ok_and(|server| server.cmp_precedence(version).is_eq())
}

#[cfg(test)]
mod tests {
    use super::*;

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
