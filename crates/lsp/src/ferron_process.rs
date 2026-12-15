use crate::{LanguageServerBinary, LanguageServerName};
use anyhow::{Context as _, Result};
use gpui::BackgroundExecutor;
use std::path::Path;
use util::command::{Child, Stdio};

pub(super) enum ServerProcess {
    Direct(Child),
    JavaProxy(JavaProxy),
}

impl ServerProcess {
    pub(super) fn spawn(
        name: &LanguageServerName,
        binary: &LanguageServerBinary,
        working_dir: &Path,
    ) -> Result<Self> {
        let java_proxy = cfg!(any(target_os = "linux", target_os = "macos", windows))
            && name.0 == "jdtls"
            && is_java_proxy(&binary.path, cfg!(windows));
        #[cfg(not(target_os = "macos"))]
        if java_proxy {
            let mut command = util::command::new_std_command(&binary.path);
            command.current_dir(working_dir).args(&binary.arguments);
            if let Some(env) = &binary.env {
                command.envs(env);
            }
            let child = util::process::Child::spawn(
                command,
                Stdio::piped(),
                Stdio::piped(),
                Stdio::piped(),
            )?;
            return Ok(Self::JavaProxy(JavaProxy(child)));
        }
        let mut command = util::command::new_command(&binary.path);
        command
            .current_dir(working_dir)
            .args(&binary.arguments)
            .envs(binary.env.clone().unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(target_os = "macos")]
        if java_proxy {
            return Ok(Self::JavaProxy(JavaProxy(
                command.spawn_with_process_group(true)?,
            )));
        }
        command
            .spawn()
            .map(Self::Direct)
            .with_context(|| format!("failed to spawn {name} command {command:?}"))
    }

    pub(super) fn child_mut(&mut self) -> &mut Child {
        match self {
            Self::Direct(child) => child,
            Self::JavaProxy(proxy) => &mut proxy.0,
        }
    }

    pub(super) fn id(&self) -> u32 {
        match self {
            Self::Direct(child) => child.id(),
            Self::JavaProxy(proxy) => proxy.0.id(),
        }
    }

    pub(super) async fn terminate(self, executor: &BackgroundExecutor) -> Result<()> {
        match self {
            Self::Direct(mut child) => child.kill()?,
            Self::JavaProxy(mut proxy) => {
                // Give the proxy a chance to forward LSP exit before cleaning up its group.
                use futures::FutureExt as _;
                futures::select! {
                    status = proxy.0.status().fuse() => { status?; },
                    _ = executor.timer(std::time::Duration::from_millis(500)).fuse() => {}
                }
            }
        }
        Ok(())
    }
}

fn is_java_proxy(path: &Path, windows: bool) -> bool {
    let Some(file) = path.file_name() else {
        return false;
    };
    if windows {
        file.eq_ignore_ascii_case("java-lsp-proxy.exe")
            || file.eq_ignore_ascii_case("java-lsp-proxy")
    } else {
        file == "java-lsp-proxy"
    }
}

#[cfg(target_os = "macos")]
type ProxyChild = Child;
#[cfg(not(target_os = "macos"))]
type ProxyChild = util::process::Child;

pub(super) struct JavaProxy(ProxyChild);

impl Drop for JavaProxy {
    fn drop(&mut self) {
        // The JVM can outlive its proxy even when the proxy exits successfully.
        if let Err(error) = self.0.kill() {
            log::warn!("Failed to terminate JDT LS process tree: {error}");
        }
    }
}

#[test]
fn java_proxy_matches_platform_executable() {
    assert!(is_java_proxy(Path::new("java-lsp-proxy"), false));
    assert!(is_java_proxy(Path::new("Java-Lsp-Proxy.EXE"), true));
    assert!(!is_java_proxy(Path::new("java-lsp-proxy.exe"), false));
    assert!(!is_java_proxy(Path::new("java.exe"), true));
    assert!(!is_java_proxy(Path::new("java-lsp-proxy.cmd"), true));
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
#[test]
fn java_proxy_exit_cleans_up_descendant() -> Result<()> {
    use futures::AsyncReadExt as _;
    use std::time::{Duration, Instant};

    let directory = util::test::TempTree::new(serde_json::json!({}));
    #[cfg(unix)]
    let (path, arguments) = {
        let path = directory.path().join("java-lsp-proxy");
        std::os::unix::fs::symlink("/bin/sh", &path)?;
        (path, vec!["-c".into(), "sleep 10 & echo ready".into()])
    };
    #[cfg(windows)]
    let (path, arguments) = {
        let path = directory.path().join("java-lsp-proxy.exe");
        std::fs::copy(
            std::env::var_os("COMSPEC").context("missing COMSPEC")?,
            &path,
        )?;
        std::fs::write(
            directory.path().join("proxy.cmd"),
            "@echo off\r\nset /p gate=\r\nstart /b ping.exe -n 11 127.0.0.1\r\necho ready\r\n",
        )?;
        (path, vec!["/d".into(), "/c".into(), "proxy.cmd".into()])
    };
    let binary = LanguageServerBinary {
        path,
        arguments,
        env: None,
    };
    let mut process = ServerProcess::spawn(
        &LanguageServerName("jdtls".into()),
        &binary,
        directory.path(),
    )?;
    let mut output = process
        .child_mut()
        .stdout
        .take()
        .context("missing proxy stdout")?;
    futures_lite::future::block_on(async {
        #[cfg(windows)]
        {
            use futures::AsyncWriteExt as _;
            // Let the test proxy spawn its descendant only after job assignment.
            process
                .child_mut()
                .stdin
                .take()
                .context("missing stdin")?
                .write_all(b"go\r\n")
                .await?;
        }
        assert!(process.child_mut().status().await?.success());
        #[cfg(windows)]
        {
            let ServerProcess::JavaProxy(proxy) = &process else {
                anyhow::bail!("unmanaged proxy")
            };
            assert_eq!(proxy.0.has_running_processes()?, Some(true));
        }
        // The orphan holds the pipe open until its process group is terminated.
        let started = Instant::now();
        drop(process);
        let mut message = Vec::new();
        output.read_to_end(&mut message).await?;
        assert!(String::from_utf8_lossy(&message).contains("ready"));
        assert!(started.elapsed() < Duration::from_secs(3));
        Ok(())
    })
}

#[cfg(test)]
#[path = "../../../ferron/tests/jdtls_native.rs"]
mod jdtls_native;
