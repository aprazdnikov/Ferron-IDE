mod status;
use super::{Launch, active_tree};
use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use db::kvp::KeyValueStore;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable};
use project::{Project, ProjectItem, ProjectPath, trusted_worktrees::TrustedWorktrees};
use settings::UiLanguage;
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use ui::{ContextMenu, DropdownMenu, ListItem, TintColor, prelude::*};
use ui_input::InputField;
use util::{
    ResultExt as _,
    command::{Stdio, new_command},
};
use workspace::{DismissDecision, ModalView, Workspace, WorkspaceDb};

gpui::actions!(ferron, [ManageSdks]);

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Kind {
    Python,
    Java,
    Node,
    Go,
    Rust,
}

pub(super) const KINDS: [Kind; 5] = [Kind::Python, Kind::Java, Kind::Node, Kind::Go, Kind::Rust];

impl Kind {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Python => "Python",
            Self::Java => "Java / Kotlin",
            Self::Node => "Node.js",
            Self::Go => "Go",
            Self::Rust => "Rust",
        }
    }
    pub(super) fn handles(self, file: &str) -> bool {
        let extension = file.rsplit_once('.').map(|(_, extension)| extension);
        match self {
            Self::Python => matches!(extension, Some("py" | "pyi" | "pyw")),
            Self::Java => matches!(extension, Some("java" | "kt" | "kts" | "groovy")),
            Self::Node => matches!(
                extension,
                Some(
                    "js" | "ts" | "jsx" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "vue" | "svelte"
                )
            ),
            Self::Go => matches!(extension, Some("go" | "mod" | "work")),
            Self::Rust => extension == Some("rs"),
        }
    }

    fn binary(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Java => "java",
            Self::Node => "node",
            Self::Go => "go",
            Self::Rust => "rustc",
        }
    }
    pub(super) fn key(self, root: &Path) -> Result<String> {
        Ok(format!(
            "ferron.sdk.{}:{}",
            self.binary(),
            root.to_str().context("Invalid project path")?
        ))
    }
    pub(super) fn read(self, root: &Path, cx: &App) -> Result<Option<PathBuf>> {
        Ok(KeyValueStore::global(cx)
            .read_kvp(&self.key(root)?)?
            .filter(|s| !s.is_empty())
            .map(PathBuf::from))
    }

    pub(super) fn set_env(self, path: &Path, env: &mut HashMap<String, String>) -> Result<()> {
        let bin = path.parent().context("Missing SDK directory")?;
        let home = bin.parent().context("Missing SDK root")?;
        let var = match self {
            Self::Java => Some("JAVA_HOME"),
            Self::Go => Some("GOROOT"),
            Self::Rust if !executable(bin, "rustup").is_file() => Some("RUSTUP_TOOLCHAIN"),
            _ => None,
        };
        if let Some(var) = var {
            env.insert(var.into(), home.to_string_lossy().into_owned());
        }
        let current = env
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();
        let paths = std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(
            std::env::split_paths(&current).filter(|dir| !dir.as_os_str().is_empty() && dir != bin),
        ))?;
        env.insert(
            "PATH".into(),
            paths
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid PATH"))?,
        );
        Ok(())
    }
}

pub(super) fn working_directory(root: &Path, cwd: Option<&str>) -> PathBuf {
    let Some(cwd) = cwd else {
        return root.to_owned();
    };
    let expanded = cwd.replace("${ZED_WORKTREE_ROOT}", "$ZED_WORKTREE_ROOT");
    let path = Path::new(&expanded);
    let path = path.strip_prefix("$ZED_WORKTREE_ROOT").unwrap_or(path);
    if path.as_os_str().is_empty() {
        return root.to_owned();
    }
    let directory = root.join(path);
    if directory.starts_with(root)
        && !directory
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        directory
    } else {
        root.to_owned()
    }
}

pub(super) fn configured(
    kind: Kind,
    root: &Path,
    cwd: Option<&str>,
    cx: &App,
) -> Result<Option<PathBuf>> {
    let directory = working_directory(root, cwd);
    Ok(assignment(root, &directory, |folder| kind.read(folder, cx))?.map(|(_, path)| path))
}

pub(super) fn assignment<'a>(
    root: &Path,
    directory: &'a Path,
    read: impl Fn(&Path) -> Result<Option<PathBuf>>,
) -> Result<Option<(&'a Path, PathBuf)>> {
    for parent in directory
        .ancestors()
        .take_while(|path| path.starts_with(root))
    {
        if let Some(path) = read(parent)? {
            return Ok(Some((parent, path)));
        }
    }
    Ok(None)
}

fn configure_task(
    task: &mut task::TaskTemplate,
    root: &Path,
    project_path: Option<&str>,
    cx: &App,
) -> Result<()> {
    let kind = match task.command.as_str() {
        "java" | "javac" | "mvn" | "gradle" | "./gradlew" | ".\\gradlew.bat" | "kotlin" => {
            Kind::Java
        }
        "npm" | "npx" | "node" | "pnpm" | "yarn" => Kind::Node,
        "go" => Kind::Go,
        "rustc" | "cargo" => Kind::Rust,
        _ => return Ok(()),
    };
    if let Some(path) = configured(kind, root, task.cwd.as_deref(), cx)? {
        ensure!(path.is_file(), "SDK unavailable: {}", path.display());
        let mut overrides = HashMap::default();
        if let Some(current) = project_path {
            overrides.insert("PATH".into(), current.into());
        }
        kind.set_env(&path, &mut overrides)?;
        for (key, value) in overrides {
            task.env.entry(key).or_insert(value);
        }
    }
    Ok(())
}

pub(super) fn configure(
    launch: &mut Launch,
    root: &Path,
    project_path: Option<&str>,
    cx: &App,
) -> Result<()> {
    match launch {
        Launch::Run(task) => configure_task(task, root, project_path, cx)?,
        Launch::Debug(scenario) => {
            if let Some(task::BuildTaskDefinition::Template { task_template, .. }) =
                &mut scenario.build
            {
                configure_task(task_template, root, project_path, cx)?;
            }
            if scenario.config.get("request").and_then(|v| v.as_str()) == Some("attach") {
                return Ok(());
            }
            let (kind, key) = match scenario.adapter.as_ref() {
                "JavaScript" => (Kind::Node, "runtimeExecutable"),
                "Java" => (Kind::Java, "javaExec"),
                _ => return Ok(()),
            };
            if let Some(map) = scenario.config.as_object_mut()
                && !map.contains_key(key)
                && let Some(path) =
                    configured(kind, root, map.get("cwd").and_then(|v| v.as_str()), cx)?
            {
                ensure!(path.is_file(), "SDK unavailable: {}", path.display());
                map.insert(key.into(), serde_json::to_value(path)?);
            }
        }
    }
    Ok(())
}

fn executable(directory: &Path, name: &str) -> PathBuf {
    directory.join(format!("{name}{}", env::consts::EXE_SUFFIX))
}

pub(super) fn python_in(root: &Path) -> PathBuf {
    executable(
        &root.join(if cfg!(windows) { "Scripts" } else { "bin" }),
        "python",
    )
}

pub(super) fn discover(root: &Path, kind: Kind) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if kind == Kind::Python {
        for name in [".venv", "venv", "env"] {
            candidates.push(python_in(&root.join(name)));
        }
        for var in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
            if let Some(folder) = env::var_os(var) {
                candidates.push(python_in(Path::new(&folder)));
                candidates.push(executable(Path::new(&folder), "python"));
            }
        }
    }
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths).filter(|dir| dir.is_absolute()) {
            candidates.push(executable(&dir, kind.binary()));
            if kind == Kind::Python {
                candidates.push(executable(&dir, "python3"));
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        if entry
                            .file_name()
                            .to_str()
                            .and_then(|name| name.strip_prefix("python3."))
                            .and_then(|suffix| suffix.strip_suffix(env::consts::EXE_SUFFIX))
                            .is_some_and(|version| {
                                !version.is_empty()
                                    && version.bytes().all(|byte| byte.is_ascii_digit())
                            })
                        {
                            candidates.push(entry.path());
                        }
                    }
                }
            }
        }
    }
    let home = env::home_dir();
    let mut folders = Vec::new();
    let mut parents = Vec::new();
    match kind {
        Kind::Java => {
            folders.extend(env::var_os("JAVA_HOME").map(PathBuf::from));
            parents.extend([
                PathBuf::from("/usr/lib/jvm"),
                PathBuf::from("/Library/Java/JavaVirtualMachines"),
            ]);
            if let Some(home) = home {
                parents.push(home.join(".sdkman/candidates/java"));
            }
        }
        Kind::Go => {
            folders.extend(env::var_os("GOROOT").map(PathBuf::from));
            folders.push("/usr/local/go".into());
            if let Some(home) = home {
                parents.push(home.join("sdk"));
            }
        }
        Kind::Rust => {
            if let Some(folder) = env::var_os("RUSTUP_HOME")
                .map(PathBuf::from)
                .or_else(|| home.map(|h| h.join(".rustup")))
            {
                parents.push(folder.join("toolchains"));
            }
        }
        Kind::Node => {
            if let Some(home) = home {
                parents.push(home.join(".nvm/versions/node"));
            }
        }
        Kind::Python => {
            if let Some(home) = home {
                for dir in [
                    ".pyenv/versions",
                    ".conda/envs",
                    "miniconda3/envs",
                    ".cache/pypoetry/virtualenvs",
                    ".local/share/uv/python",
                ] {
                    parents.push(home.join(dir));
                }
            }
        }
    }
    for parent in parents {
        if let Ok(entries) = std::fs::read_dir(parent) {
            folders.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
    for folder in folders {
        candidates.push(executable(&folder.join("bin"), kind.binary()));
        if kind == Kind::Java {
            candidates.push(executable(&folder.join("Contents/Home/bin"), "java"));
        }
        if cfg!(windows) {
            candidates.push(executable(&folder, kind.binary()));
        }
    }
    let mut found = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for path in candidates
        .into_iter()
        .filter(|p| p.is_absolute() && p.is_file())
    {
        let path = if matches!(kind, Kind::Java | Kind::Go) {
            path.canonicalize().unwrap_or(path)
        } else {
            path
        };
        // A venv executable may link to the system Python. Preserve its own directory.
        let identity = path
            .parent()
            .and_then(|dir| dir.canonicalize().ok())
            .zip(path.file_name())
            .map(|(dir, name)| dir.join(name))
            .unwrap_or_else(|| path.clone());
        if seen.insert(identity) {
            found.push(path);
        }
    }
    found
}

pub(super) fn normalize(kind: Kind, path: PathBuf) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Enter an absolute path");
    let path = if path.is_dir() {
        if cfg!(windows) && executable(&path, kind.binary()).is_file() {
            executable(&path, kind.binary())
        } else if kind == Kind::Python {
            python_in(&path)
        } else {
            executable(&path.join("bin"), kind.binary())
        }
    } else {
        path
    };
    ensure!(path.is_file(), "File not found: {}", path.display());
    if kind == Kind::Python {
        return Ok(path);
    }
    let path = if matches!(kind, Kind::Java | Kind::Go) {
        path.canonicalize()?
    } else {
        path
    };
    ensure!(
        path.file_name() == executable(Path::new(""), kind.binary()).file_name(),
        "Expected {}",
        kind.binary()
    );
    let bin = path.parent().context("Missing SDK directory")?;
    if kind == Kind::Java {
        ensure!(executable(bin, "javac").is_file(), "JDK required (javac)");
    }
    if kind == Kind::Rust {
        ensure!(executable(bin, "cargo").is_file(), "Cargo unavailable");
    }
    Ok(path)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Check,
    Apply,
    Reset,
    Create(&'static str),
}

pub(super) async fn execute(mut command: util::command::Command, root: &Path) -> Result<String> {
    let output = command
        .current_dir(root)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(
        output.status.success(),
        "{} · {}",
        output.status,
        message.trim().chars().take(240).collect::<String>()
    );
    Ok(message.trim().to_owned())
}

pub(super) async fn inspect(
    root: &Path,
    kind: Kind,
    path: PathBuf,
    operation: Operation,
) -> Result<(PathBuf, String)> {
    let mut path = if operation == Operation::Create("Conda") {
        PathBuf::new()
    } else {
        normalize(kind, path)?
    };
    if let Operation::Create(provider) = operation {
        let dest = root.join(".venv");
        ensure!(
            !dest.try_exists()? && !dest.is_symlink(),
            ".venv already exists"
        );
        let mut command = match provider {
            "venv" => {
                let mut command = new_command(&path);
                command.args(["-m", "venv"]).arg(&dest);
                command
            }
            "uv" => {
                let mut command = new_command("uv");
                command
                    .args(["venv", "--no-python-downloads", "--python"])
                    .arg(&path)
                    .arg(&dest);
                command
            }
            "Poetry" => {
                ensure!(
                    root.join("pyproject.toml").is_file(),
                    "pyproject.toml required"
                );
                let mut command = new_command("poetry");
                command
                    .env("POETRY_VIRTUALENVS_IN_PROJECT", "true")
                    .env("POETRY_VIRTUALENVS_CREATE", "true")
                    .args(["env", "use"])
                    .arg(&path);
                command
            }
            "Conda" => {
                let mut command = new_command("conda");
                command
                    .args(["create", "--yes", "--prefix"])
                    .arg(&dest)
                    .arg("python");
                command
            }
            _ => anyhow::bail!("Unknown provider"),
        };
        command.env_remove("VIRTUAL_ENV").env_remove("CONDA_PREFIX");
        execute(command, root).await?;
        path = if provider == "Conda" && cfg!(windows) {
            executable(&dest, "python")
        } else {
            python_in(&dest)
        };
        ensure!(path.is_file(), "Missing interpreter: {}", path.display());
    }
    let mut command = new_command(&path);
    command.arg(match kind {
        Kind::Go => "version",
        Kind::Java => "-version",
        _ => "--version",
    });
    let version = execute(command, root).await?;
    let version = version.lines().next().context("Missing version")?;
    let valid = match kind {
        Kind::Python => version.starts_with("Python "),
        Kind::Java => version.contains("version") || version.starts_with("openjdk "),
        Kind::Node => version.starts_with('v'),
        Kind::Rust => version.starts_with("rustc "),
        Kind::Go => version.starts_with("go version "),
    };
    ensure!(valid, "Unexpected version: {version}");
    Ok((path, version.chars().take(100).collect()))
}

struct Manager {
    workspace: gpui::WeakEntity<Workspace>,
    project: Entity<Project>,
    location: ProjectPath,
    root: PathBuf,
    focus: FocusHandle,
    input: Entity<InputField>,
    kind: Kind,
    found: Vec<PathBuf>,
    selected: Option<PathBuf>,
    provider: &'static str,
    busy: bool,
    status: Result<String, String>,
}

pub(super) fn trusted(project: &Project, cx: &App) -> bool {
    project.is_local() && !TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx)
}

pub(super) fn changed(cx: &mut App) {
    cx.set_global(status::SdkChanged);
}

pub(super) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        if let Some(window) = window {
            status::install(workspace, window, cx);
        }
        let project = workspace.project().read(cx);
        if project.is_local() {
            let environment = project.environment().clone();
            environment.update(cx, |environment, _| {
                environment.set_local_provider(
                    |root, directory, base, cx| {
                        use futures::FutureExt as _;
                        let store = KeyValueStore::global(cx);
                        cx.background_spawn(async move {
                            let mut environment = base.await;
                            for kind in [Kind::Java, Kind::Node, Kind::Rust, Kind::Go] {
                                for folder in directory
                                    .ancestors()
                                    .take_while(|folder| folder.starts_with(root.as_ref()))
                                {
                                    let Some(path) = kind
                                        .key(folder)
                                        .and_then(|key| store.read_kvp(&key))
                                        .log_err()
                                        .flatten()
                                        .map(PathBuf::from)
                                    else {
                                        continue;
                                    };
                                    if path.is_file() {
                                        let mut scoped = environment.clone().unwrap_or_default();
                                        if kind.set_env(&path, &mut scoped).log_err().is_some() {
                                            environment = Some(scoped);
                                        }
                                    }
                                    break;
                                }
                            }
                            environment
                        })
                        .shared()
                    },
                    |root, directory, cx| {
                        directory
                            .ancestors()
                            .take_while(|folder| folder.starts_with(root))
                            .take_while(|folder| *folder != root)
                            .find(|folder| {
                                [Kind::Java, Kind::Node, Kind::Go, Kind::Rust]
                                    .iter()
                                    .any(|kind| kind.read(folder, cx).log_err().flatten().is_some())
                            })
                            .map(Path::to_owned)
                    },
                )
            });
        }
        workspace.register_action(|workspace, _: &ManageSdks, window, cx| {
            let Some(tree) = active_tree(workspace, cx) else {
                workspace.show_error(
                    anyhow::anyhow!(UiLanguage::label(cx, "Open a trusted local project")),
                    cx,
                );
                return;
            };
            let location = ProjectPath::root_path(tree.read(cx).id());
            open(workspace, tree, location, Kind::Python, window, cx);
        });
    })
    .detach();
}
pub(super) fn open(
    workspace: &mut Workspace,
    tree: Entity<project::Worktree>,
    location: ProjectPath,
    kind: Kind,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let root = tree.read(cx).absolutize(&location.path);
    let project = workspace.project().clone();
    let owner = workspace.weak_handle();
    workspace.toggle_modal(window, cx, move |window, cx| {
        let input = cx.new(|cx| InputField::new(window, cx, "…").tab_stop(true));
        let mut manager = Manager {
            workspace: owner,
            project,
            location,
            root,
            focus: cx.focus_handle(),
            input,
            kind: Kind::Python,
            found: Vec::new(),
            selected: None,
            provider: "venv",
            busy: false,
            status: Ok(String::new()),
        };
        manager.refresh(kind, window, cx);
        manager
    });
}

impl Manager {
    fn refresh(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.kind = kind;
        self.found.clear();
        self.selected = None;
        self.input.update(cx, |field, cx| field.clear(window, cx));
        if !trusted(self.project.read(cx), cx) {
            self.status = Err(UiLanguage::label(cx, "Open a trusted local project").into());
            cx.notify();
            return;
        }
        let root = self.root.clone();
        let current = if kind == Kind::Python {
            Some(
                self.project
                    .read(cx)
                    .active_toolchain(self.location.clone(), "Python".into(), cx),
            )
        } else {
            None
        };
        let scan = cx.background_spawn(async move { discover(&root, kind) });
        self.busy = true;
        self.status = Ok(UiLanguage::label(cx, "Scanning…").into());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let found = scan.await;
            let active = if let Some(current) = current {
                current
                    .await
                    .map(|tool| PathBuf::from(tool.path.to_string()))
            } else {
                None
            };
            this.update_in(cx, |manager, window, cx| {
                manager.busy = false;
                manager.found = found;
                manager.status = Ok(String::new());
                if kind == Kind::Python {
                    manager.selected = active;
                } else {
                    match kind.read(&manager.root, cx) {
                        Ok(path) => manager.selected = path,
                        Err(error) => manager.status = Err(error.to_string()),
                    }
                }
                if let Some(path) = manager.selected.as_ref().or_else(|| manager.found.first()) {
                    manager.input.update(cx, |field, cx| {
                        field.set_text(&path.to_string_lossy(), window, cx)
                    });
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn perform(&mut self, operation: Operation, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !trusted(self.project.read(cx), cx) {
            return;
        }
        let root = self.root.clone();
        let kind = self.kind;
        let path = PathBuf::from(self.input.read(cx).text(cx));
        let project = self.project.clone();
        let location = self.location.clone();
        let workspace = self.workspace.clone();
        let store = KeyValueStore::global(cx);
        let db = WorkspaceDb::global(cx);
        self.busy = true;
        self.status = Ok(UiLanguage::label(cx, "Working…").into());
        cx.notify();
        let timeout = cx.background_executor().timer(Duration::from_secs(
            if matches!(operation, Operation::Create(_)) {
                300
            } else {
                15
            },
        ));
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<Option<(PathBuf, String)>> = async {
                if operation == Operation::Reset {
                    store.delete_kvp(kind.key(&root)?).await?;
                    return Ok(None);
                }
                let folder = root.clone();
                let job = cx
                    .background_spawn(async move { inspect(&folder, kind, path, operation).await });
                let (path, version) = match futures::future::select(job, timeout).await {
                    futures::future::Either::Left((result, _)) => result?,
                    _ => anyhow::bail!("SDK timeout"),
                };
                if operation == Operation::Apply {
                    if kind == Kind::Python {
                        let id = workspace
                            .read_with(cx, |workspace, _| workspace.database_id())?
                            .context("Workspace unavailable")?;
                        let mut tool = project
                            .read_with(cx, |project, cx| {
                                project.resolve_toolchain(path.clone(), "Python".into(), cx)
                            })
                            .await?;
                        if let Some(data) = tool.as_json.as_object_mut() {
                            data.insert(
                                "ferron_sdk_scope".into(),
                                location.path.as_unix_str().into(),
                            );
                        }
                        let worktree_root = project
                            .read_with(cx, |project, cx| {
                                project
                                    .worktree_for_id(location.worktree_id, cx)
                                    .map(|tree| tree.read(cx).abs_path())
                            })
                            .context("Project unavailable")?;
                        db.set_toolchain(id, worktree_root, location.path.clone(), tool.clone())
                            .await?;
                        project
                            .update(cx, |project, cx| {
                                project.activate_toolchain(location, tool, cx)
                            })
                            .await
                            .context("Activation failed")?;
                    } else {
                        store
                            .write_kvp(
                                kind.key(&root)?,
                                path.to_str().context("Invalid SDK path")?.to_owned(),
                            )
                            .await?;
                    }
                }
                Ok(Some((path, version)))
            }
            .await;
            this.update_in(cx, |manager, window, cx| {
                let mut restarting = std::collections::BTreeSet::new();
                if result.is_ok() && matches!(operation, Operation::Apply | Operation::Reset) {
                    changed(cx);
                    let buffers: Vec<_> = manager
                        .project
                        .read(cx)
                        .opened_buffers(cx)
                        .into_iter()
                        .filter(|buffer| {
                            buffer.read(cx).project_path(cx).is_some_and(|path| {
                                path.worktree_id == manager.location.worktree_id
                                    && path.path.starts_with(&manager.location.path)
                                    && kind.handles(path.path.as_unix_str())
                            })
                        })
                        .collect();
                    if !buffers.is_empty() {
                        let store = manager.project.read(cx).lsp_store();
                        for buffer in &buffers {
                            if let Some(ids) = store
                                .read(cx)
                                .language_server_ids_for_opened_buffer(buffer.read(cx).remote_id())
                            {
                                for id in ids {
                                    if let Some(server) = store.read(cx).language_server_for_id(*id)
                                    {
                                        restarting.insert(server.name().0.to_string());
                                    }
                                }
                            }
                        }
                        manager.project.update(cx, |project, cx| {
                            project.restart_language_servers_for_buffers(
                                buffers,
                                Default::default(),
                                cx,
                            )
                        });
                    }
                }
                manager.busy = false;
                match result {
                    Ok(None) => manager.refresh(kind, window, cx),
                    Ok(Some((path, version))) => {
                        manager.input.update(cx, |field, cx| {
                            field.set_text(&path.to_string_lossy(), window, cx)
                        });
                        if !manager.found.contains(&path) {
                            manager.found.insert(0, path.clone());
                        }
                        let state = match operation {
                            Operation::Apply => {
                                manager.selected = Some(path);
                                UiLanguage::label(cx, "Saved")
                            }
                            Operation::Create(_) => {
                                UiLanguage::label(cx, "Created. Apply to activate.")
                            }
                            _ => UiLanguage::label(cx, "Version"),
                        };
                        let mut status = format!("{state} · {version}");
                        if matches!(operation, Operation::Apply) {
                            if !restarting.is_empty() {
                                status.push_str(&format!(
                                    " · {} {}",
                                    UiLanguage::label(cx, "Restart requested"),
                                    restarting.into_iter().collect::<Vec<_>>().join(", ")
                                ));
                            }
                            status.push_str(" · ");
                            status.push_str(UiLanguage::label(
                                cx,
                                "Restart running tasks and debug sessions",
                            ));
                        }
                        manager.status = Ok(status);
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        let language = UiLanguage::current(cx);
                        manager.status =
                            Err(if let Some((title, details)) = message.split_once(": ") {
                                format!("{}: {details}", language.translate(title))
                            } else {
                                language.translate(&message).into()
                            });
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
}

impl EventEmitter<DismissEvent> for Manager {}
impl Focusable for Manager {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl ModalView for Manager {
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        DismissDecision::Dismiss(!self.busy)
    }
}

impl Render for Manager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let colors = cx.theme().colors().clone();
        let enabled = !self.busy && trusted(self.project.read(cx), cx);
        let owner = cx.weak_entity();
        let providers = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for name in ["venv", "uv", "Poetry", "Conda"] {
                let owner = owner.clone();
                menu = menu.entry(name, None, move |_, cx| {
                    owner
                        .update(cx, |this, cx| {
                            if !this.busy {
                                this.provider = name;
                                cx.notify();
                            }
                        })
                        .log_err();
                });
            }
            menu
        });
        let button = |title: &'static str, operation| {
            Button::new(title, language.translate(title))
                .disabled(!enabled)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.perform(operation, window, cx)),
                )
        };
        let mut tabs = v_flex()
            .w(rems(10.))
            .h_full()
            .bg(colors.panel_background)
            .p_2()
            .gap_1();
        for kind in KINDS {
            tabs = tabs.child(
                ListItem::new(kind.binary())
                    .toggle_state(self.kind == kind)
                    .child(Label::new(kind.title()))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.refresh(kind, window, cx)),
                    ),
            );
        }
        let mut list = v_flex()
            .id("sdk-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (index, path) in self.found.iter().enumerate() {
            let selected = self.selected.as_ref() == Some(path);
            let path = path.to_string_lossy().to_string();
            list = list.child(
                ListItem::new(index)
                    .toggle_state(selected)
                    .child(Label::new(path.clone()).truncate())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.busy {
                            this.input
                                .update(cx, |field, cx| field.set_text(&path, window, cx));
                            this.status = Ok(String::new());
                            cx.notify();
                        }
                    })),
            );
        }
        let kind = self.kind;
        let active = self
            .selected
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| language.translate("Automatic").to_string());
        let form = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(Label::new(kind.title()))
                    .child(
                        Button::new("refresh", language.translate("Refresh"))
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.refresh(kind, window, cx)
                            })),
                    ),
            )
            .child(
                Label::new(format!("{} · {active}", language.translate("Active")))
                    .color(Color::Accent)
                    .truncate(),
            )
            .child(list)
            .child(
                Label::new(language.translate("Executable or SDK directory"))
                    .size(LabelSize::Small),
            )
            .child(self.input.clone())
            .when(kind == Kind::Python, |form| {
                form.child(
                    h_flex()
                        .gap_2()
                        .child(DropdownMenu::new("provider", self.provider, providers))
                        .child(button("Create .venv", Operation::Create(self.provider))),
                )
            })
            .child(match &self.status {
                Ok(status) => Label::new(status.clone()).color(Color::Muted),
                Err(error) => Label::new(error.clone()).color(Color::Error),
            });
        let size = window.viewport_size();
        v_flex()
            .track_focus(&self.focus)
            .key_context("FerronSdkManager")
            .w(size.width.min(px(880.)) * 0.95)
            .h(size.height.min(px(660.)) * 0.9)
            .elevation_3(cx)
            .map(|surface| ui::studio::popup(surface, cx))
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                if !this.busy {
                    cx.emit(DismissEvent)
                }
            }))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                h_flex()
                    .p_3()
                    .gap_3()
                    .map(|bar| ui::studio::dialog_bar(bar, cx))
                    .border_b_1()
                    .border_color(colors.border)
                    .child(Label::new(
                        language.translate("Project SDKs and environments"),
                    ))
                    .child(
                        Label::new(self.root.display().to_string())
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .child(h_flex().flex_1().min_h_0().child(tabs).child(form))
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .map(|bar| ui::studio::dialog_bar(bar, cx))
                    .border_t_1()
                    .border_color(colors.border)
                    .child(button("Check version", Operation::Check))
                    .when(kind != Kind::Python, |row| {
                        row.child(button("Reset to default", Operation::Reset))
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("close", language.translate("Close"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        button("Apply", Operation::Apply)
                            .style(ButtonStyle::Tinted(TintColor::Accent)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_settings_are_scoped_by_root_and_kind() -> Result<()> {
        let first = Path::new("/projects/one");
        let second = Path::new("/projects/two");
        assert_ne!(Kind::Go.key(first)?, Kind::Go.key(second)?);
        assert_ne!(Kind::Node.key(first)?, Kind::Go.key(first)?);
        assert!(normalize(Kind::Python, "relative/bin/python".into()).is_err());
        Ok(())
    }

    #[test]
    fn sdk_bin_precedes_inherited_paths() -> Result<()> {
        let sdk = env::temp_dir().join("test SDK");
        let bin = sdk.join("bin");
        let inherited = env::temp_dir().join("other");
        for (kind, name) in [
            (Kind::Go, "GOROOT"),
            (Kind::Java, "JAVA_HOME"),
            (Kind::Rust, "RUSTUP_TOOLCHAIN"),
        ] {
            let mut vars = HashMap::default();
            vars.insert(name.into(), "inherited".into());
            vars.insert("PATH".into(), inherited.to_string_lossy().to_string());
            kind.set_env(&executable(&bin, kind.binary()), &mut vars)?;
            assert_eq!(vars.get(name).map(Path::new), Some(sdk.as_path()));
            let path = vars.get("PATH").context("PATH missing")?;
            assert_eq!(
                env::split_paths(path).collect::<Vec<_>>(),
                [bin.clone(), inherited.clone()]
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires local Python, uv and Poetry"]
    fn create_local_environments() -> Result<()> {
        for provider in ["venv", "uv", "Poetry"]
            .into_iter()
            .chain(env::var_os("FER_CONDA").map(|_| "Conda"))
        {
            let root =
                env::temp_dir().join(format!("ferron sdk {} {provider}", std::process::id()));
            std::fs::create_dir(&root)?;
            let result = (|| -> Result<()> {
                std::fs::write(
                    root.join("pyproject.toml"),
                    "[project]\nname='example'\nversion='0.1.0'\nrequires-python='>=3.11'\n",
                )?;
                let create = || {
                    futures::executor::block_on(inspect(
                        &root,
                        Kind::Python,
                        PathBuf::from("/usr/bin/python3"),
                        Operation::Create(provider),
                    ))
                };
                let (path, version) = create().with_context(|| provider)?;
                assert_eq!(path, python_in(&root.join(".venv")));
                assert!(version.starts_with("Python 3."));
                let marker = root.join(".venv/marker");
                std::fs::write(&marker, "keep")?;
                assert!(create().is_err());
                assert_eq!(std::fs::read_to_string(marker)?, "keep");
                Ok(())
            })();
            std::fs::remove_dir_all(&root)?;
            result?;
        }
        Ok(())
    }
}

pub(super) fn detected_path(kind: Kind, root: &Path, directory: &Path) -> Option<PathBuf> {
    status::fallback(kind, root, directory).path
}
