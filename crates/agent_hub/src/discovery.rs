use std::{
    io::Read as _,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result, bail, ensure};

const TIMEOUT: Duration = Duration::from_secs(3);
const OUTPUT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Installation {
    source: PathBuf,
    path: PathBuf,
    modified: SystemTime,
    length: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    identity: std::sync::Arc<same_file::Handle>,
}

#[derive(Clone, Debug)]
pub struct Capabilities {
    pub version: String,
    pub memory_mcp: bool,
    pub memory_project_identity: bool,
    pub memory_read_only: bool,
    pub desktop_open: bool,
    pub legacy: bool,
    pub service: bool,
    pub isolated_owner: bool,
    installation: Installation,
}

#[derive(serde::Deserialize)]
struct Report {
    app_version: String,
    features: Vec<String>,
    #[serde(default)]
    ipc_versions: Vec<String>,
}

pub fn outside_projects(path: &Path, roots: &[PathBuf]) -> bool {
    #[cfg(windows)]
    if hub_client::local::check_local_drive(path).is_err() {
        return false;
    }
    roots.iter().all(|root| {
        #[cfg(windows)]
        if hub_client::local::check_local_drive(root).is_err() {
            return false;
        }
        !path.starts_with(root)
            && (cfg!(target_os = "linux")
                || path
                    .ancestors()
                    .all(|ancestor| match ancestor.try_exists() {
                        Ok(false) => true,
                        Ok(true) => same_file::is_same_file(ancestor, root).is_ok_and(|same| !same),
                        Err(_) => false,
                    }))
    })
}

pub fn discover(saved: Option<&Path>, project_roots: &[PathBuf]) -> Result<Installation> {
    let roots = project_roots
        .iter()
        .map(|root| {
            #[cfg(windows)]
            hub_client::local::check_local_drive(root)?;
            root.canonicalize()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let validate = |source: &Path| {
        let installation = Installation::inspect(source)?;
        for root in &roots {
            ensure!(
                !installation.path.starts_with(root)
                    && !source.starts_with(root)
                    && (cfg!(target_os = "linux")
                        || !installation.path.ancestors().skip(1).any(|parent| {
                            same_file::is_same_file(parent, root).unwrap_or(true)
                        })),
                "Project executable"
            );
        }
        Ok(installation)
    };
    if let Some(saved) = saved {
        return validate(saved);
    }
    #[cfg(target_os = "macos")]
    return validate(&mac_bundle(
        std::env::home_dir().as_deref(),
        Path::new("/Applications"),
    )?);
    #[cfg(not(target_os = "macos"))]
    {
        for candidate in candidates() {
            if let Ok(installation) = validate(&candidate) {
                return Ok(installation);
            }
        }
        bail!("Agent Hub not found")
    }
}

#[cfg(any(test, target_os = "macos"))]
fn mac_bundle(home: Option<&Path>, system: &Path) -> Result<PathBuf> {
    if let Some(home) = home {
        let bundle = home.join("Applications/agent-hub.app");
        match bundle.symlink_metadata() {
            Ok(_) => return Ok(bundle),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(system.join("agent-hub.app"))
}

#[test]
fn mac_discovery_falls_back_only_for_absence() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let home = directory.path();
    let system = home.join("system");
    let global = system.join("agent-hub.app");
    let preferred = home.join("Applications/agent-hub.app");
    std::fs::create_dir_all(&global)?;
    assert_eq!(mac_bundle(Some(home), &system)?, global);
    std::fs::create_dir_all(&preferred)?;
    assert_eq!(mac_bundle(Some(home), &system)?, preferred);
    std::fs::remove_dir(&preferred)?;
    std::fs::write(&preferred, b"invalid")?;
    assert_eq!(mac_bundle(Some(home), &system)?, preferred);
    Ok(())
}

#[cfg(windows)]
fn candidates() -> impl Iterator<Item = PathBuf> {
    directories::BaseDirs::new()
        .map(|dirs| dirs.data_local_dir().to_owned())
        .filter(|root| root.is_absolute())
        .map(|root| root.join("Programs/agent-hub/agent-hub.exe"))
        .into_iter()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn candidates() -> impl Iterator<Item = PathBuf> {
    [
        "/usr/local/bin/agent-hub",
        "/usr/bin/agent-hub",
        "/opt/agent-hub/agent-hub",
    ]
    .map(PathBuf::from)
    .into_iter()
    .chain(std::env::home_dir().map(|home| home.join(".local/bin/agent-hub")))
}

pub(crate) fn configure_isolated(command: &mut Command, home: &Path) {
    command
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("AGENT_HUB_ISOLATED_PROFILE", home)
        .env("PATH", "/usr/bin:/bin");
}

impl Installation {
    fn inspect(source: &Path) -> Result<Self> {
        ensure!(source.is_absolute(), "Relative executable");
        #[cfg(windows)]
        hub_client::local::check_local_drive(source)?;
        #[cfg(windows)]
        ensure!(
            matches!(source.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_) | std::path::Prefix::Disk(_))),
            "Expected a local drive"
        );
        #[cfg(target_os = "macos")]
        let path = if source.extension().is_some_and(|ext| ext == "app") {
            let bundle = source.canonicalize()?;
            let executable = bundle.join("Contents/MacOS/agent-hub").canonicalize()?;
            ensure!(
                executable.starts_with(bundle),
                "Executable outside application"
            );
            executable
        } else {
            source.canonicalize()?
        };
        #[cfg(not(target_os = "macos"))]
        let path = source.canonicalize()?;
        #[cfg(windows)]
        let identity = {
            hub_client::local::check_local_drive(&path)?;
            ensure!(
                matches!(path.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_) | std::path::Prefix::Disk(_)))
                    && path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
                "Expected a local executable"
            );
            std::sync::Arc::new(same_file::Handle::from_path(&path)?)
        };
        let metadata = path.metadata()?;
        ensure!(metadata.is_file(), "Expected an executable file");
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt as _;
            ensure!(
                metadata.mode() & 0o111 != 0 && metadata.mode() & 0o002 == 0,
                "Unsafe executable permissions"
            );
            (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        Ok(Self {
            source: source.to_owned(),
            path,
            modified: metadata.modified()?,
            length: metadata.len(),
            #[cfg(any(unix, windows))]
            identity,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn verify(&self) -> Result<()> {
        ensure!(Self::inspect(&self.source)? == *self, "Agent Hub changed");
        Ok(())
    }

    pub fn command(&self) -> Result<Command> {
        self.verify()?;
        let mut command = Command::new(&self.path);
        command.env_clear();
        for name in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "SystemRoot",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "XDG_RUNTIME_DIR",
            "LANG",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command.current_dir(self.path.parent().context("Missing executable directory")?);
        Ok(command)
    }

    pub fn probe(&self, cancelled: &AtomicBool) -> Result<Capabilities> {
        self.probe_in(cancelled, None, Instant::now() + TIMEOUT * 3)
    }

    pub(crate) fn probe_in(
        &self,
        cancelled: &AtomicBool,
        home: Option<&Path>,
        deadline: Instant,
    ) -> Result<Capabilities> {
        let probe = |argument| {
            self.run(
                argument,
                deadline.min(Instant::now() + TIMEOUT),
                cancelled,
                home,
            )
        };
        // Old and new Hub builds both report 1.6.0. Unknown flags launch the old GUI.
        let (status, help) = probe("--help")?;
        ensure!(status.success(), "Capabilities check failed");
        let help = std::str::from_utf8(&help)?;
        let legacy = !help
            .split_whitespace()
            .any(|flag| flag == "--capabilities-json");
        if legacy && !help.split_whitespace().any(|flag| flag == "--version") {
            ensure!(help.starts_with("agent-hub "), "Unknown executable");
            return Ok(Capabilities {
                version: String::new(),
                memory_mcp: false,
                memory_project_identity: false,
                memory_read_only: false,
                desktop_open: false,
                legacy: true,
                service: false,
                isolated_owner: false,
                installation: self.clone(),
            });
        }
        let (status, output) = probe("--version")?;
        ensure!(status.success(), "Version check failed");
        let version = std::str::from_utf8(&output)?
            .trim()
            .strip_prefix("agent-hub ")
            .context("Unknown executable")?;
        ensure!(
            !version.is_empty() && version.len() <= 128 && !version.contains(char::is_whitespace),
            "Invalid version"
        );
        let mut service = false;
        let features = if legacy
            && (version == "1.6.0" || help.split_whitespace().any(|flag| flag == "--memory-mcp"))
        {
            vec!["memory_mcp".to_owned()]
        } else if legacy {
            Vec::new()
        } else {
            let (status, output) = probe("--capabilities-json")?;
            ensure!(status.success(), "Capabilities check failed");
            let report: Report = serde_json::from_slice(&output)?;
            ensure!(
                report.app_version == version,
                "Mismatched Agent Hub versions"
            );
            service = help.split_whitespace().any(|flag| flag == "--service")
                && report
                    .ipc_versions
                    .iter()
                    .any(|version| version == crate::protocol::VERSION);
            report.features
        };
        let supports = |name| features.iter().any(|feature| feature == name);
        Ok(Capabilities {
            version: version.to_owned(),
            memory_mcp: supports("memory_mcp"),
            memory_project_identity: supports("memory_project_identity"),
            memory_read_only: supports("memory_read_only"),
            desktop_open: supports("desktop_open"),
            legacy,
            service,
            isolated_owner: !legacy
                && help
                    .split_whitespace()
                    .any(|flag| flag == "--start-service"),
            installation: self.clone(),
        })
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "The bounded probe runs on the background executor and needs synchronous kill and wait"
    )]
    pub(crate) fn run(
        &self,
        argument: &str,
        deadline: Instant,
        cancelled: &AtomicBool,
        home: Option<&Path>,
    ) -> Result<(ExitStatus, Vec<u8>)> {
        ensure!(Instant::now() < deadline, "Probe timed out");
        let mut command = self.command()?;
        if let Some(home) = home {
            configure_isolated(&mut command, home);
        }
        ensure!(!cancelled.load(Ordering::Acquire), "Cancelled");
        ensure!(Instant::now() < deadline, "Probe timed out");
        let mut child = command
            .arg(argument)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;

        let result = (|| {
            let stdout = child.stdout.take().context("Missing probe stdout")?;
            let (sender, receiver) = mpsc::channel();
            thread::Builder::new().spawn(move || {
                let mut bytes = Vec::new();
                let result = stdout
                    .take((OUTPUT_LIMIT + 1) as u64)
                    .read_to_end(&mut bytes)
                    .map(|_| bytes);
                drop(sender.send(result));
            })?;
            let bytes = loop {
                ensure!(!cancelled.load(Ordering::Acquire), "Cancelled");
                ensure!(Instant::now() < deadline, "Probe timed out");
                match receiver.recv_timeout(
                    Duration::from_millis(15)
                        .min(deadline.saturating_duration_since(Instant::now())),
                ) {
                    Ok(bytes) => break bytes?,
                    Err(mpsc::RecvTimeoutError::Disconnected) => bail!("Probe failed"),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                }
            };
            ensure!(bytes.len() <= OUTPUT_LIMIT, "Probe output too large");
            loop {
                ensure!(!cancelled.load(Ordering::Acquire), "Cancelled");
                ensure!(Instant::now() < deadline, "Probe timed out");
                if let Some(status) = child.try_wait()? {
                    return Ok((status, bytes));
                }
                thread::sleep(
                    Duration::from_millis(5)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        })();
        if result.is_err() {
            child.kill()?;
            child.wait()?;
        }
        result
    }
}

impl Capabilities {
    pub fn open_desktop(&self, installation: &Installation, cancelled: &AtomicBool) -> Result<()> {
        ensure!(
            self.desktop_open && self.installation == *installation,
            "Desktop unavailable"
        );
        let (status, _) =
            installation.run("--open-desktop", Instant::now() + TIMEOUT, cancelled, None)?;
        ensure!(status.success(), "Desktop unavailable");
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn profile_must_be_outside_every_project_before_creation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let parent = directory.path().canonicalize()?;
    let root = parent.join("Project");
    std::fs::create_dir(&root)?;
    let roots = std::slice::from_ref(&root);
    assert!(!outside_projects(&root.join("missing/profile"), roots));
    assert!(outside_projects(&parent.join("profile"), roots));
    assert!(!parent.join("profile").try_exists()?);
    Ok(())
}

#[cfg(all(windows, test))]
#[test]
fn local_aliases_preserve_identity_and_never_grant_project_trust() -> Result<()> {
    for unsafe_path in [
        r"\\server\share\agent-hub.exe",
        r"\\?\UNC\server\share\agent-hub.exe",
        r"\\.\pipe\agent-hub",
    ] {
        assert!(discover(Some(Path::new(unsafe_path)), &[]).is_err());
    }
    let directory = tempfile::tempdir()?;
    let canonical = directory.path().canonicalize()?;
    let plain = PathBuf::from(
        canonical
            .to_str()
            .and_then(|path| path.strip_prefix(r"\\?\"))
            .context("Expected a verbatim drive path")?,
    );
    let pin = crate::memory::Directory::capture(&plain)?;
    assert!(pin.matches(&canonical));
    assert!(!outside_projects(&plain.join("profile"), &[canonical]));
    let program = plain.join("agent-hub.exe");
    std::fs::write(&program, b"not executed")?;
    let selected = discover(Some(&program), &[])?;
    std::fs::rename(&program, plain.join("old.exe"))?;
    std::fs::write(&program, b"not executed")?;
    assert!(selected.verify().is_err());
    Ok(())
}

#[cfg(all(target_os = "macos", test))]
#[test]
fn mac_bundle_must_resolve_inside_its_own_tree() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let directory = tempfile::tempdir()?;
    let base = directory
        .path()
        .canonicalize()?
        .join("long application path ".repeat(6));
    let bundle = base.join("agent-hub.app");
    let program = bundle.join("Contents/MacOS/agent-hub");
    std::fs::create_dir_all(program.parent().context("Missing bundle")?)?;
    std::fs::write(&program, b"not executed")?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;
    let selected = discover(Some(&bundle), &[])?;
    assert_eq!(selected.path(), program);
    let outside = base.join("outside");
    std::fs::rename(&program, &outside)?;
    symlink(outside, &program)?;
    assert!(selected.verify().is_err());
    assert!(discover(Some(&bundle), &[]).is_err());
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    fn script(path: &Path, body: &str) -> Result<()> {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    #[test]
    fn project_cannot_supply_binary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let project = directory.path().join("Проект 1");
        std::fs::create_dir(&project)?;
        let binary = project.join("agent-hub");
        script(&binary, "exit 0")?;
        let link = directory.path().join("hub");
        symlink(&binary, &link)?;
        assert!(discover(Some(&link), &[project]).is_err());
        assert!(discover(Some(Path::new("agent-hub")), &[]).is_err());
        Ok(())
    }

    #[test]
    fn changed_binary_invalidates_confirmation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("agent-hub");
        script(&binary, "exit 0")?;
        let installation = discover(Some(&binary), &[])?;
        std::fs::rename(&binary, binary.with_extension("old"))?;
        script(&binary, "exit 0")?;
        assert!(installation.command().is_err());
        Ok(())
    }

    #[test]
    fn desktop_requires_advertised_support() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("Мой Hub");
        script(
            &binary,
            r#"case "$1" in
--version) echo 'agent-hub 1.0.0';;
--help) echo 'agent-hub --capabilities-json';;
--capabilities-json) echo '{"app_version":"1.0.0","features":["memory_mcp","memory_read_only","desktop_open"]}';;
--open-desktop) exit 0;;
*) exit 1;;
esac"#,
        )?;
        let installation = discover(Some(&binary), &[])?;
        let capabilities = installation.probe(&AtomicBool::default())?;
        assert!(capabilities.memory_mcp && capabilities.memory_read_only);
        assert!(!capabilities.memory_project_identity);
        capabilities.open_desktop(&installation, &AtomicBool::default())?;
        script(
            &binary,
            r#"case "$1" in
--version) echo 'agent-hub 1.6.0';;
--help) echo 'agent-hub --version';;
*) echo 'Desktop started';;
esac"#,
        )?;
        let installation = discover(Some(&binary), &[])?;
        let legacy = installation.probe(&AtomicBool::default())?;
        assert!(legacy.legacy && legacy.memory_mcp && !legacy.memory_read_only);
        assert!(
            legacy
                .open_desktop(&installation, &AtomicBool::default())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn pre_memory_hub_does_not_offer_tools() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("agent-hub");
        script(
            &binary,
            r#"case "$1" in
--help) echo 'agent-hub --cli';;
*) exit 1;;
esac"#,
        )?;
        let capabilities = discover(Some(&binary), &[])?.probe(&AtomicBool::default())?;
        assert!(capabilities.legacy && !capabilities.memory_mcp && !capabilities.desktop_open);
        Ok(())
    }

    #[test]
    fn cancellation_stops_pending_probe_and_next_launch() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("hub");
        script(
            &binary,
            r#"echo "$1" >> calls
exec sleep 2"#,
        )?;
        let installation = discover(Some(&binary), &[])?;
        let cancelled = AtomicBool::default();
        let calls = directory.path().join("calls");
        thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..100 {
                    if calls.exists() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                cancelled.store(true, Ordering::Release);
            });
            assert!(installation.probe(&cancelled).is_err());
        });
        assert!(installation.probe(&cancelled).is_err());
        assert_eq!(std::fs::read_to_string(calls)?, "--help\n");
        Ok(())
    }

    #[test]
    fn environment_is_filtered_for_all_modes() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("hub");
        script(
            &binary,
            r#"test -z "$FERRON_FAKE_SECRET" || exit 1
echo "$1" >> calls
case "$1" in
--help) echo 'agent-hub --capabilities-json';;
--version) echo 'agent-hub 1.6.0';;
--capabilities-json) echo '{"app_version":"1.6.0","features":["desktop_open","memory_mcp"]}';;
esac"#,
        )?;
        let installation = discover(Some(&binary), &[])?;
        assert!(
            installation
                .command()?
                .get_envs()
                .all(|(name, _)| name != "FERRON_FAKE_SECRET")
        );
        let cancelled = AtomicBool::default();
        installation
            .probe(&cancelled)?
            .open_desktop(&installation, &cancelled)?;
        assert!(
            installation
                .run("--memory-mcp", Instant::now() + TIMEOUT, &cancelled, None)?
                .0
                .success()
        );
        assert_eq!(
            std::fs::read_to_string(directory.path().join("calls"))?
                .lines()
                .count(),
            5
        );
        Ok(())
    }

    #[test]
    fn probes_have_time_and_output_limits() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("hub");
        for body in ["exec sleep 5", "exec yes"] {
            script(&binary, body)?;
            let installation = discover(Some(&binary), &[])?;
            assert!(
                installation
                    .run(
                        "--version",
                        Instant::now() + Duration::from_millis(100),
                        &AtomicBool::default(),
                        None
                    )
                    .is_err()
            );
        }
        Ok(())
    }
}
