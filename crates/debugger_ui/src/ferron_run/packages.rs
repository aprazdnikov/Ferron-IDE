mod jvm;
mod reports;
use super::{
    active_tree,
    new_project::tool,
    sdk::{self, Kind},
};
use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable};
use project::{Project, WorktreeId};
use settings::UiLanguage;
use std::{path::PathBuf, time::Duration};
use ui::{ContextMenu, DropdownMenu, ListItem, prelude::*};
use ui_input::InputField;
use util::{
    ResultExt as _,
    command::{Stdio, new_command},
    rel_path::RelPath,
};
use workspace::{DismissDecision, ModalView, Workspace, ferron::ManagePackages};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    Pnpm,
    Yarn,
    Uv,
    Poetry,
    Maven,
    Gradle,
    GradleKts,
    Catalog,
    Npm,
    Cargo,
    Go,
    Pip,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Tree,
    Outdated,
    List,
    Search,
    Install,
    Update,
    Remove,
}
impl Operation {
    fn changes(self) -> bool {
        matches!(self, Self::Install | Self::Update | Self::Remove)
    }
}

impl Provider {
    fn manifest(self) -> &'static str {
        match self {
            Self::Npm | Self::Pnpm | Self::Yarn => "package.json",
            Self::Uv | Self::Poetry => "pyproject.toml",
            Self::Maven => "pom.xml",
            Self::Gradle => "build.gradle",
            Self::GradleKts => "build.gradle.kts",
            Self::Catalog => "gradle/libs.versions.toml",
            Self::Cargo => "Cargo.toml",
            Self::Go => "go.mod",
            Self::Pip => ".venv/pyvenv.cfg",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "Yarn",
            Self::Uv => "uv",
            Self::Poetry => "Poetry",
            Self::Maven => "Maven",
            Self::Gradle => "Gradle",
            Self::GradleKts => "Gradle Kotlin DSL",
            Self::Catalog => "Gradle · libs.versions.toml",
            Self::Cargo => "Cargo",
            Self::Go => "Go Modules",
            Self::Pip => "pip · .venv",
        }
    }

    fn args(self, operation: Operation, name: &str, version: &str) -> Result<Vec<String>> {
        use Operation::*;
        if matches!(operation, Tree | Outdated) {
            return self.report(operation);
        }
        let valid_part = |part: &str| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && !part.contains("..")
        };
        if operation != List {
            let valid = match self {
                Self::Maven | Self::Gradle | Self::GradleKts | Self::Catalog => {
                    jvm::coordinate(name)
                }
                Self::Npm | Self::Pnpm | Self::Yarn if name.starts_with('@') => {
                    name.trim_start_matches('@')
                        .split_once('/')
                        .is_some_and(|(scope, package)| valid_part(scope) && valid_part(package))
                        && !name.starts_with("@@")
                }
                Self::Go => {
                    name.split('/').all(valid_part) && name.contains('/') && name.contains('.')
                }
                Self::Cargo => valid_part(name) && !name.contains('.'),
                _ => valid_part(name),
            };
            ensure!(name.len() <= 214 && valid, "Invalid package name");
        }
        let version = if matches!(operation, Install | Update) {
            version
        } else {
            ""
        };
        ensure!(
            version.is_empty()
                || (version.len() <= 80
                    && version
                        .trim_start_matches('v')
                        .starts_with(|c: char| c.is_ascii_digit())
                    && version
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
                    && !version.contains("..")),
            "Invalid package version"
        );
        if !matches!(self, Self::Pip | Self::Npm | Self::Go | Self::Cargo) {
            return self.additional_args(operation, name, version);
        }
        let target = if version.is_empty() {
            name.to_string()
        } else if self == Self::Pip {
            format!("{name}=={version}")
        } else {
            format!("{name}@{version}")
        };
        let args = match self {
            Self::Npm => {
                let mut args = vec![
                    "--global=false",
                    "--ignore-scripts",
                    "--no-audit",
                    "--no-fund",
                ];
                args.extend(match operation {
                    Tree | Outdated => return self.report(operation),
                    List => vec!["ls", "--depth=0", "--json"],
                    Search => vec!["search", "--json", "--searchlimit=30", name],
                    Install => vec!["install", "--save", &target],
                    Update if version.is_empty() => vec!["update", name],
                    Update => vec!["install", "--save", &target],
                    Remove => vec!["uninstall", name],
                });
                args
            }
            Self::Cargo => match operation {
                Tree | Outdated => return self.report(operation),
                List => vec![
                    "tree",
                    "--locked",
                    "--offline",
                    "--depth",
                    "1",
                    "--prefix",
                    "depth",
                    "--edges",
                    "normal,build,dev",
                ],
                Search => vec!["search", name, "--limit", "30"],
                Install => vec!["add", &target],
                Update if version.is_empty() => vec!["update", "-p", name],
                Update => vec!["update", "-p", name, "--precise", version],
                Remove => vec!["remove", name],
            },
            Self::Go => match operation {
                Tree | Outdated => return self.report(operation),
                List => vec!["list", "-mod=readonly", "-m", "all"],
                Search => vec!["list", "-mod=readonly", "-m", "-versions", name],
                Install | Update | Remove => {
                    let revision = if operation == Remove {
                        "none"
                    } else if version.is_empty() {
                        "latest"
                    } else {
                        version
                    };
                    return Ok(vec!["get".into(), format!("{name}@{revision}")]);
                }
            },
            Self::Pip => {
                let mut args = vec![
                    "-I",
                    "-m",
                    "pip",
                    "--require-virtualenv",
                    "--disable-pip-version-check",
                    "--no-input",
                ];
                args.extend(match operation {
                    Tree | Outdated => return self.report(operation),
                    List => vec!["list", "--local", "--format=json"],
                    Search => vec!["index", "versions", name],
                    Install => vec!["install", &target],
                    Update => vec!["install", "--upgrade", &target],
                    Remove => vec!["uninstall", "-y", name],
                });
                args
            }
            _ => return self.additional_args(operation, name, version),
        };
        Ok(args.into_iter().map(str::to_owned).collect())
    }

    fn parse(self, operation: Operation, output: &str) -> Result<Vec<(String, String)>> {
        use serde_json::Value;
        let mut rows = Vec::new();
        if matches!(self, Self::Pnpm | Self::Yarn) {
            return reports::node_list(self, output);
        }
        if self == Self::Npm
            || (matches!(self, Self::Pip | Self::Poetry | Self::Uv) && operation == Operation::List)
        {
            let value: Value = serde_json::from_str(output)?;
            if let Some(array) = value.as_array() {
                for item in array {
                    if let Some(name) = item["name"].as_str() {
                        rows.push((
                            name.to_owned(),
                            item["version"].as_str().unwrap_or_default().into(),
                        ));
                    }
                }
            } else if let Some(items) = value["dependencies"].as_object() {
                for (name, item) in items {
                    rows.push((name.clone(), item["version"].as_str().unwrap_or("—").into()));
                }
            }
        } else {
            for line in output.lines() {
                let mut words = line.split_whitespace();
                let Some(name) = words.next() else { continue };
                let name = if self == Self::Cargo && operation == Operation::List {
                    let Some(dependency) = name.strip_prefix('1') else {
                        continue;
                    };
                    dependency
                } else {
                    name
                };
                match (self, operation) {
                    (Self::Cargo, Operation::Search) if words.next() == Some("=") => {
                        if let Some(version) = words.next() {
                            rows.push((name.into(), version.trim_matches('"').into()));
                        }
                    }
                    (Self::Pip, Operation::Search) => {
                        if let Some(versions) = line.strip_prefix("Available versions: ") {
                            let package = output.split_whitespace().next().unwrap_or_default();
                            rows.extend(
                                versions
                                    .split(", ")
                                    .map(|version| (package.to_owned(), version.to_owned())),
                            );
                        }
                    }
                    (Self::Go, Operation::Search) => rows.extend(
                        words
                            .rev()
                            .map(|version| (name.to_owned(), version.to_owned())),
                    ),
                    (_, Operation::List) => {
                        if let Some(version) = words.next().and_then(|word| word.strip_prefix('v'))
                            && version.starts_with(|c: char| c.is_ascii_digit())
                        {
                            rows.push((
                                name.into(),
                                if self == Self::Go {
                                    format!("v{version}")
                                } else {
                                    version.to_owned()
                                },
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        if operation == Operation::List {
            rows.sort();
            rows.dedup();
        }
        Ok(rows)
    }
}

#[derive(Clone)]
struct Target {
    directory: std::sync::Arc<RelPath>,
    id: WorktreeId,
    root: PathBuf,
    provider: Provider,
}
#[derive(Clone)]
struct Request {
    target: Target,
    operation: Operation,
    program: PathBuf,
    args: Vec<String>,
    environment: HashMap<String, String>,
    edit: Option<jvm::Edit>,
}

impl Target {
    fn check_writable(&self, directory: &RelPath, project: &Project, cx: &App) -> Result<()> {
        let files: &[&str] = match self.provider {
            Provider::Pnpm => &["package.json", "pnpm-lock.yaml"],
            Provider::Yarn => &["package.json", "yarn.lock"],
            Provider::Uv => &["pyproject.toml", "uv.lock"],
            Provider::Poetry => &["pyproject.toml", "poetry.lock"],
            Provider::Maven | Provider::Gradle | Provider::GradleKts | Provider::Catalog => {
                &[self.provider.manifest()]
            }
            Provider::Npm => &["package.json", "package-lock.json", "npm-shrinkwrap.json"],
            Provider::Cargo => &["Cargo.toml", "Cargo.lock"],
            Provider::Go => &["go.mod", "go.sum"],
            Provider::Pip => &[".venv/pyvenv.cfg"],
        };
        // Workspace tools may update an ancestor manifest or lockfile too.
        let shared = matches!(
            self.provider,
            Provider::Cargo | Provider::Npm | Provider::Pnpm | Provider::Yarn
        );
        let mut current = Some(directory);
        while let Some(directory) = current {
            for file in files {
                let path = project::ProjectPath {
                    worktree_id: self.id,
                    path: directory.join(RelPath::from_unix_str(file)?).into_arc(),
                };
                super::editor::check_buffer(project, &path, cx)?;
            }
            if !shared {
                break;
            }
            current = directory.parent();
        }
        Ok(())
    }

    fn request(
        &self,
        operation: Operation,
        name: &str,
        version: &str,
        cx: &App,
    ) -> Result<Request> {
        let provider = self.provider;
        let args = provider.args(operation, name, version)?;
        let mut environment = HashMap::default();
        let program = if (provider.jvm() && operation != Operation::Tree)
            || (operation == Operation::Search
                && matches!(provider, Provider::Poetry | Provider::Uv))
        {
            self.root.join(provider.manifest())
        } else if matches!(provider, Provider::Uv | Provider::Poetry) {
            tool(
                if provider == Provider::Uv {
                    "uv"
                } else {
                    "poetry"
                },
                None,
            )?
        } else if provider == Provider::Pip {
            sdk::python_in(&self.root.join(".venv"))
        } else {
            let (kind, command) = match provider {
                Provider::Npm => (Kind::Node, "npm"),
                Provider::Pnpm => (Kind::Node, "pnpm"),
                Provider::Yarn => (Kind::Node, "yarn"),
                Provider::Maven => (Kind::Java, "mvn"),
                Provider::Gradle | Provider::GradleKts | Provider::Catalog => {
                    (Kind::Java, "gradle")
                }
                Provider::Cargo => (Kind::Rust, "cargo"),
                _ => (Kind::Go, "go"),
            };
            let mut base = self.root.as_path();
            for _ in self
                .directory
                .as_unix_str()
                .split('/')
                .filter(|part| !part.is_empty())
            {
                base = base
                    .parent()
                    .context("Project changed. Reopen the manager.")?;
            }
            let selected = sdk::assignment(base, &self.root, |path| kind.read(path, cx))?
                .map(|(_, path)| path);
            if let Some(path) = &selected {
                ensure!(path.is_file(), "SDK unavailable: {}", path.display());
                kind.set_env(path, &mut environment)?;
            }
            let wrapper = match provider {
                Provider::Gradle | Provider::GradleKts | Provider::Catalog => {
                    Some(if cfg!(windows) {
                        "gradlew.bat"
                    } else {
                        "gradlew"
                    })
                }
                Provider::Maven => Some(if cfg!(windows) { "mvnw.cmd" } else { "mvnw" }),
                _ => None,
            };
            if let Some(path) = wrapper
                .map(|name| self.root.join(name))
                .filter(|path| path.is_file())
            {
                path
            } else {
                tool(command, selected.as_deref().and_then(|path| path.parent()))?
            }
        };
        Ok(Request {
            target: self.clone(),
            operation,
            program,
            args,
            environment,
            edit: None,
        })
    }
}

impl Request {
    fn read_manifest(&self) -> Result<String> {
        let file = self.target.root.join(self.target.provider.manifest());
        let meta = file.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= 1024 * 1024,
            "Manifest unavailable"
        );
        Ok(std::fs::read_to_string(file)?)
    }

    async fn execute(&self) -> Result<Vec<(String, String)>> {
        let root = &self.target.root;
        let provider = self.target.provider;
        let manifest = root.join(provider.manifest());
        ensure!(
            manifest.is_file() && !manifest.is_symlink(),
            "{}",
            if provider == Provider::Pip {
                "Missing project virtual environment"
            } else {
                "Manifest unavailable"
            }
        );
        if provider == Provider::Catalog {
            ensure!(
                !root.join("gradle").is_symlink(),
                "Cannot edit linked or read-only manifests"
            );
        }
        if provider == Provider::Pip {
            ensure!(
                !root.join(".venv").is_symlink() && self.program.is_file(),
                "Missing project virtual environment"
            );
        }
        if provider.jvm() && self.operation == Operation::List {
            return jvm::list(provider, &self.read_manifest()?);
        }
        if self.operation.changes() && matches!(provider, Provider::Uv | Provider::Poetry) {
            if provider == Provider::Uv {
                ensure!(
                    !self
                        .read_manifest()?
                        .lines()
                        .any(|line| line.trim().starts_with("[tool.poetry")),
                    "Use the package manager selected by the project"
                );
            }
            let other = if provider == Provider::Uv {
                "poetry.lock"
            } else {
                "uv.lock"
            };
            ensure!(
                !root.join(other).exists() && !root.join(".venv").is_symlink(),
                "Use the package manager selected by the project"
            );
        }
        if matches!(provider, Provider::Npm | Provider::Pnpm | Provider::Yarn)
            && self.operation.changes()
        {
            let manager = match provider {
                Provider::Pnpm => "pnpm",
                Provider::Yarn => "yarn",
                _ => "npm",
            };
            let package: serde_json::Value = serde_json::from_str(&self.read_manifest()?)?;
            let configured = package
                .get("packageManager")
                .and_then(|value| value.as_str());
            ensure!(
                configured.is_none_or(|value| value.starts_with(&format!("{manager}@")))
                    && [
                        ("pnpm", "pnpm-lock.yaml"),
                        ("yarn", "yarn.lock"),
                        ("npm", "package-lock.json"),
                        ("npm", "npm-shrinkwrap.json"),
                        ("bun", "bun.lock"),
                        ("bun", "bun.lockb")
                    ]
                    .iter()
                    .all(|(owner, file)| *owner == manager || !root.join(file).exists()),
                "Use the package manager selected by the project"
            );
        }
        let mut command = new_command(&self.program);
        let mut args = self.args.clone();
        let lookup = self.operation == Operation::Search
            && matches!(provider, Provider::Pnpm | Provider::Yarn);
        let mut berry = false;
        if provider == Provider::Yarn {
            let package: serde_json::Value = serde_json::from_str(&self.read_manifest()?)?;
            let configured = package["packageManager"]
                .as_str()
                .and_then(|value| value.strip_prefix("yarn@"));
            let version = new_command(&self.program)
                .current_dir(root)
                .envs(&self.environment)
                .arg("--version")
                .output()
                .await?;
            ensure!(version.status.success(), "Yarn unavailable");
            let major = std::str::from_utf8(&version.stdout)?
                .trim()
                .split('.')
                .next()
                .context("Missing Yarn version")?
                .parse::<u32>()?;
            berry = major >= 2;
            ensure!(
                (berry || !root.join(".yarnrc.yml").exists())
                    && configured.is_none_or(|value| value.starts_with(&format!("{major}."))),
                "Use the package manager selected by the project"
            );
            command.env("YARN_ENABLE_SCRIPTS", "false");
            if berry {
                use Operation::*;
                let target = || self.args.last().cloned().context("Missing package");
                args = match self.operation {
                    Install | Update => vec!["add".into(), target()?],
                    Remove => vec!["remove".into(), target()?],
                    Search => vec![
                        "npm".into(),
                        "info".into(),
                        target()?,
                        "--fields".into(),
                        "version".into(),
                        "--json".into(),
                    ],
                    Tree => vec![
                        "info".into(),
                        "--all".into(),
                        "--recursive".into(),
                        "--name-only".into(),
                    ],
                    List => vec!["info".into(), "--name-only".into(), "--json".into()],
                    Outdated => anyhow::bail!("Yarn outdated requires Yarn Classic"),
                };
            } else if lookup {
                args = vec![
                    "info".into(),
                    args.first().context("Missing package")?.clone(),
                    "version".into(),
                    "--json".into(),
                    "--non-interactive".into(),
                ];
            }
        } else if lookup {
            args = vec![
                "view".into(),
                args.first().context("Missing package")?.clone(),
                "version".into(),
                "--json".into(),
            ];
        }
        command
            .args(args)
            .envs(&self.environment)
            .current_dir(root)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if matches!(provider, Provider::Uv | Provider::Poetry) {
            command
                .env_remove("VIRTUAL_ENV")
                .env_remove("CONDA_PREFIX")
                .env("POETRY_VIRTUALENVS_CREATE", "true")
                .env("POETRY_VIRTUALENVS_IN_PROJECT", "true")
                .env("UV_PROJECT_ENVIRONMENT", root.join(".venv"));
            if provider == Provider::Uv && self.operation == Operation::List {
                let python = sdk::python_in(&root.join(".venv"));
                ensure!(python.is_file(), "Missing project virtual environment");
                command.env("UV_PYTHON", python);
            }
        }
        if provider == Provider::Go {
            command.env("GOWORK", "off");
        }
        if provider == Provider::Pip {
            for key in [
                "PIP_TARGET",
                "PIP_PREFIX",
                "PIP_USER",
                "PIP_ROOT",
                "PYTHONPATH",
                "PYTHONHOME",
            ] {
                command.env_remove(key);
            }
            command.env(
                "PIP_CONFIG_FILE",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            );
        }
        let output = command.output().await?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if provider == Provider::Yarn && self.operation == Operation::Outdated {
            return reports::yarn_outdated(output.status.code(), &stdout, &stderr);
        }
        if lookup {
            ensure!(
                output.status.success(),
                "Registry lookup failed ({})",
                output.status
            );
            for line in stdout.lines() {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(line)
                    && let Some(version) = value
                        .as_str()
                        .or_else(|| value["version"].as_str())
                        .or_else(|| value["data"].as_str())
                    && version.starts_with(|c: char| c.is_ascii_digit())
                {
                    return Ok(vec![(
                        self.args.first().context("Missing package")?.clone(),
                        version.to_owned(),
                    )]);
                }
            }
            anyhow::bail!("Missing package version");
        }
        if berry && output.status.success() && self.operation == Operation::List {
            return Ok(stdout
                .lines()
                .filter_map(|line| {
                    let value = serde_json::from_str::<String>(line).ok()?;
                    let (name, version) = value.split_once("@npm:")?;
                    Some((name.into(), version.into()))
                })
                .collect());
        }
        ensure!(
            output.status.success()
                || (self.operation == Operation::Outdated
                    && matches!(provider, Provider::Npm | Provider::Pnpm)
                    && output.status.code() == Some(1)
                    && !stdout.trim().is_empty()
                    && !stderr.contains("error")),
            "{} · {}",
            output.status,
            if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            }
            .chars()
            .take(500)
            .collect::<String>()
        );
        if self.operation.changes() {
            return Ok(Vec::new());
        }
        if matches!(self.operation, Operation::Tree | Operation::Outdated) {
            let text = if provider == Provider::Cargo && self.operation == Operation::Outdated {
                stderr
            } else {
                stdout
            };
            return Ok(text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| (line.to_owned(), String::new()))
                .collect());
        }
        provider.parse(self.operation, &stdout)
    }
}

struct Manager {
    project: Entity<Project>,
    targets: Vec<Target>,
    current: Target,
    focus: FocusHandle,
    name: Entity<InputField>,
    version: Entity<InputField>,
    pending: Option<Request>,
    busy: bool,
    rows: Vec<(String, String)>,
    search_results: bool,
    report: bool,
    message: String,
    failed: bool,
}

pub(super) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ManagePackages, window, cx| {
            open(workspace, None, window, cx);
        });
    })
    .detach();
}
pub(super) fn open(
    workspace: &mut Workspace,
    only: Option<project::ProjectPath>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    if !sdk::trusted(project.read(cx), cx) {
        workspace.show_error(
            anyhow::anyhow!(UiLanguage::label(cx, "Choose a trusted local folder")),
            cx,
        );
        return;
    }
    let active = active_tree(workspace, cx).map(|tree| tree.read(cx).id());
    let directory = only
        .as_ref()
        .map(|location| location.path.clone())
        .unwrap_or_else(RelPath::empty_arc);
    let trees = workspace
        .visible_worktrees(cx)
        .map(|tree| tree.read(cx).snapshot())
        .collect::<Vec<_>>();
    let scan = cx.background_spawn(async move {
        let mut targets = Vec::new();
        for tree in trees {
            if only
                .as_ref()
                .is_some_and(|location| tree.id() != location.worktree_id)
            {
                continue;
            }
            let mut directories = std::collections::BTreeSet::from([directory.clone()]);
            if only.is_none() {
                for entry in tree
                    .entries(false, 0)
                    .filter(|entry| !entry.is_external && !entry.is_dir())
                {
                    let path = entry.path.as_unix_str();
                    if matches!(
                        path.rsplit('/').next(),
                        Some(
                            "package.json"
                                | "Cargo.toml"
                                | "go.mod"
                                | "pom.xml"
                                | "build.gradle"
                                | "build.gradle.kts"
                                | "pyproject.toml"
                                | "requirements.txt"
                        )
                    ) && !path.split('/').any(|part| {
                        matches!(
                            part,
                            "node_modules" | "target" | ".venv" | "vendor" | ".yarn"
                        )
                    }) && let Some(parent) = entry.path.parent()
                    {
                        directories.insert(parent.to_owned().into_arc());
                    }
                }
            }
            for directory in directories {
                let present = |name: &str| {
                    RelPath::from_unix_str(name)
                        .ok()
                        .and_then(|path| tree.entry_for_path(&directory.join(path)))
                        .is_some()
                };
                let mut providers = vec![
                    Provider::Npm,
                    Provider::Pnpm,
                    Provider::Yarn,
                    Provider::Cargo,
                    Provider::Go,
                    Provider::Pip,
                    Provider::Uv,
                    Provider::Poetry,
                    Provider::Maven,
                    Provider::Gradle,
                    Provider::GradleKts,
                    Provider::Catalog,
                ];
                providers.sort_by_key(|provider| !match provider {
                    Provider::Pnpm => present("pnpm-lock.yaml"),
                    Provider::Yarn => present("yarn.lock"),
                    Provider::Poetry => present("poetry.lock"),
                    Provider::Uv => present("uv.lock"),
                    _ => false,
                });
                for provider in providers {
                    let names: &[&str] = if provider == Provider::Pip {
                        &[".venv", "pyproject.toml", "requirements.txt"]
                    } else {
                        &[provider.manifest()]
                    };
                    if names.iter().any(|name| present(name)) {
                        targets.push(Target {
                            directory: directory.clone(),
                            id: tree.id(),
                            root: tree.absolutize(&directory),
                            provider,
                        });
                    }
                }
            }
        }
        targets.sort_by_key(|target| Some(target.id) != active);
        if let Some(first) = targets.first()
            && first.provider == Provider::Npm
        {
            use super::build::System;
            let selected = match System::node(&first.root) {
                Ok(System::Pnpm) => Provider::Pnpm,
                Ok(System::Yarn) => Provider::Yarn,
                _ => Provider::Npm,
            };
            if let Some(index) = targets
                .iter()
                .position(|target| target.root == first.root && target.provider == selected)
            {
                targets.swap(0, index);
            }
        }
        targets
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let targets = scan.await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                if sdk::trusted(project.read(cx), cx) {
                    show_targets(workspace, project, targets, window, cx);
                }
            })
            .log_err();
    })
    .detach();
}

fn show_targets(
    workspace: &mut Workspace,
    project: Entity<Project>,
    targets: Vec<Target>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(current) = targets.first().cloned() else {
        workspace.show_error(
            anyhow::anyhow!(UiLanguage::label(cx, "No supported project found")),
            cx,
        );
        return;
    };
    workspace.toggle_modal(window, cx, move |window, cx| {
        let language = UiLanguage::current(cx);
        let name = cx.new(|cx| {
            InputField::new(window, cx, "…")
                .label(language.translate("Package name"))
                .tab_stop(true)
                .tab_index(1)
        });
        let version = cx.new(|cx| {
            InputField::new(window, cx, "…")
                .label(language.translate("Version (optional)"))
                .tab_stop(true)
                .tab_index(2)
        });
        Manager {
            project,
            targets,
            current,
            focus: cx.focus_handle(),
            name,
            version,
            pending: None,
            busy: false,
            rows: Vec::new(),
            search_results: false,
            report: false,
            message: language
                .translate("Select a package or enter its name")
                .into(),
            failed: false,
        }
    });
}

impl Manager {
    fn prepare(&mut self, operation: Operation, cx: &mut Context<Self>) {
        if self.busy || self.pending.is_some() {
            return;
        }
        self.failed = false;
        self.message.clear();
        match self.current.request(
            operation,
            self.name.read(cx).text(cx).trim(),
            self.version.read(cx).text(cx).trim(),
            cx,
        ) {
            Ok(mut request) if request.target.provider.jvm() && operation.changes() => {
                self.busy = true;
                let prepare = cx.background_spawn(async move {
                    let original = request.read_manifest()?;
                    request.edit = Some(jvm::edit(&request, original)?);
                    anyhow::Ok(request)
                });
                cx.spawn(async move |this, cx| {
                    let result = prepare.await;
                    this.update(cx, |manager, cx| {
                        manager.busy = false;
                        match result {
                            Ok(request) => manager.pending = Some(request),
                            Err(error) => manager.error(error, cx),
                        }
                        cx.notify();
                    })
                    .log_err();
                })
                .detach();
            }
            Ok(request) if operation.changes() => self.pending = Some(request),
            Ok(request) => self.run(request, cx),
            Err(error) => self.error(error, cx),
        }
        cx.notify();
    }

    fn error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.failed = true;
        let message = format!("{error:#}");
        let language = UiLanguage::current(cx);
        self.message = if let Some((title, details)) = message.split_once(": ") {
            format!("{}: {details}", language.translate(title))
        } else {
            language.translate(&message).into()
        };
        cx.notify();
    }

    fn run(&mut self, request: Request, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        let language = UiLanguage::current(cx);
        if (request.target.provider == Provider::Catalog
            && request.target.root.join("gradle").is_symlink())
            || !sdk::trusted(project, cx)
            || !project
                .worktree_for_id(request.target.id, cx)
                .is_some_and(|tree| {
                    tree.read(cx).absolutize(&request.target.directory) == request.target.root
                        && (request.target.directory.is_empty()
                            || tree
                                .read(cx)
                                .entry_for_path(&request.target.directory)
                                .is_some_and(|entry| entry.is_dir() && !entry.is_external))
                })
        {
            self.error(anyhow::anyhow!("Project changed. Reopen the manager."), cx);
            return;
        }
        if request.operation.changes()
            && let Err(error) =
                request
                    .target
                    .check_writable(&request.target.directory, project, cx)
        {
            self.error(error, cx);
            return;
        }
        let fs = project.fs().clone();
        self.busy = true;
        self.report = matches!(request.operation, Operation::Tree | Operation::Outdated);
        self.rows.clear();
        self.search_results = request.operation == Operation::Search;
        self.message = language.translate("Running command…").into();
        let changes = request.operation.changes();
        let updates = request.operation == Operation::Outdated;
        let timeout = cx
            .background_executor()
            .timer(Duration::from_secs(if changes { 300 } else { 60 }));
        let client = cx.http_client();
        let job = cx.background_spawn(async move {
            if let Some(edit) = request.edit {
                let file = request.program;
                let meta = fs
                    .metadata(&file)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("Manifest unavailable"))?;
                ensure!(
                    meta.is_writable && !meta.is_symlink,
                    "Cannot edit linked or read-only manifests"
                );
                ensure!(
                    fs.load(&file).await? == edit.original,
                    "Manifest changed. Try again."
                );
                fs.atomic_write(file, edit.updated).await?;
                Ok(Vec::new())
            } else if (request.operation == Operation::Search
                && (request.target.provider.jvm()
                    || matches!(request.target.provider, Provider::Uv | Provider::Poetry)))
                || (request.operation == Operation::Outdated && request.target.provider.jvm())
            {
                reports::registry(&request, client.as_ref()).await
            } else {
                request.execute().await
            }
        });
        cx.spawn(async move |this, cx| {
            let result = match futures::future::select(job, timeout).await {
                futures::future::Either::Left((result, _)) => result,
                _ => Err(anyhow::anyhow!("Package operation timed out")),
            };
            this.update(cx, |manager, cx| {
                manager.busy = false;
                match result {
                    Ok(rows) => {
                        manager.message = if changes {
                            language.translate("Package operation completed").into()
                        } else if rows.is_empty() && updates {
                            language.translate("No updates found").into()
                        } else if rows.is_empty() {
                            language.translate("No packages found").into()
                        } else {
                            format!("{} · {}", language.translate("Results"), rows.len())
                        };
                        manager.rows = rows;
                    }
                    Err(error) => manager.error(error, cx),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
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
        let owner = cx.weak_entity();
        let targets = self.targets.clone();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for target in targets.clone() {
                let owner = owner.clone();
                menu = menu.entry(
                    format!("{} · {}", target.provider.label(), target.root.display()),
                    None,
                    move |window, cx| {
                        owner
                            .update(cx, |manager, cx| {
                                if manager.busy || manager.pending.is_some() {
                                    return;
                                }
                                manager.current = target.clone();
                                manager.rows.clear();
                                manager.name.update(cx, |field, cx| field.clear(window, cx));
                                manager
                                    .version
                                    .update(cx, |field, cx| field.clear(window, cx));
                                manager.message.clear();
                                manager.failed = false;
                                cx.notify();
                            })
                            .log_err();
                    },
                );
            }
            menu
        });
        let size = window.viewport_size();
        let mut frame = v_flex()
            .track_focus(&self.focus)
            .key_context("PackageManager")
            .w(size.width.min(px(820.)) * 0.95)
            .h(size.height.min(px(660.)) * 0.9)
            .elevation_3(cx)
            .overflow_hidden()
            .p_4()
            .gap_3()
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                if this.pending.take().is_some() {
                    cx.notify();
                } else if !this.busy {
                    cx.emit(DismissEvent);
                }
            }))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                h_flex()
                    .gap_3()
                    .child(Headline::new(language.translate("Package manager")))
                    .child(DropdownMenu::new(
                        "provider",
                        self.current.provider.label(),
                        menu,
                    )),
            )
            .child(
                Label::new(self.current.root.display().to_string())
                    .color(Color::Muted)
                    .truncate(),
            );
        if let Some(request) = &self.pending {
            let editing = request.edit.is_some();
            let command = request
                .edit
                .as_ref()
                .map(|edit| format!("{}\n{}", request.program.display(), edit.preview))
                .unwrap_or_else(|| {
                    let command = format!("{:?} {}", request.program, request.args.join(" "));
                    if request.target.provider == Provider::Yarn && let Some(target) = request.args.last() {
                        let verb = if request.operation == Operation::Remove {"remove"} else {"add"};
                        format!("Yarn 1 · {command}\nYarn 2+ · YARN_ENABLE_SCRIPTS=false {:?} {verb} {target}",request.program)
                    } else {command}
                });
            let warning = language.translate(if editing {
                "Save the manifest and run the dependency tree to resolve packages."
            } else {
                "Package operations may run third-party code and change other dependencies."
            });
            return frame
                .child(
                    v_flex()
                        .id("dependency-preview")
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex_1()
                        .gap_3()
                        .p_3()
                        .bg(colors.panel_background)
                        .child(Label::new(language.translate(if editing {
                            "Manifest preview"
                        } else {
                            "Review command"
                        })))
                        .child(Label::new(command).color(Color::Accent))
                        .child(Label::new(warning)),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel", language.translate("Cancel")).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.pending = None;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            Button::new(
                                "confirm",
                                language.translate(if editing { "Save manifest" } else { "Run" }),
                            )
                            .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(request) = this.pending.take() {
                                    this.run(request, cx);
                                }
                            })),
                        ),
                );
        }
        frame = frame
            .child(
                h_flex()
                    .gap_3()
                    .child(div().flex_1().child(self.name.clone()))
                    .child(div().w_48().child(self.version.clone())),
            )
            .child(
                h_flex().gap_2().flex_wrap().children(
                    [
                        ("Load versions", Operation::List),
                        (
                            match self.current.provider {
                                Provider::Pnpm | Provider::Yarn => "Search npm",
                                Provider::Poetry | Provider::Uv => "Search PyPI",
                                _ => "Search",
                            },
                            Operation::Search,
                        ),
                        ("Install", Operation::Install),
                        ("Update", Operation::Update),
                        ("Delete", Operation::Remove),
                    ]
                    .into_iter()
                    .map(|(title, operation)| {
                        Button::new(title, language.translate(title))
                            .disabled(
                                self.busy
                                    || (self.current.provider == Provider::Catalog
                                        && matches!(
                                            operation,
                                            Operation::Install | Operation::Remove
                                        )),
                            )
                            .style(if operation == Operation::List {
                                ButtonStyle::Tinted(ui::TintColor::Accent)
                            } else {
                                ButtonStyle::Outlined
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.prepare(operation, cx)),
                            )
                    }),
                ),
            );
        if matches!(self.current.provider, Provider::Go | Provider::Pip) {
            frame = frame.child(
                Label::new(language.translate("Use the exact package name for pip and Go."))
                    .color(Color::Muted)
                    .size(LabelSize::Small),
            );
        }
        if self.current.provider == Provider::Pip {
            frame = frame.child(
                Label::new(language.translate(
                    "Only the project .venv changes. Requirements files stay unchanged.",
                ))
                .color(Color::Muted)
                .size(LabelSize::Small),
            );
        }
        if self.current.provider.jvm() {
            frame=frame.child(Label::new(language.translate("Use group:artifact and a literal version. Search and update checks use Maven Central.")).size(LabelSize::Small))
            .child(Label::new(language.translate("Dependency reports can run project build scripts.")).color(Color::Muted).size(LabelSize::Small));
        }
        let list = gpui::uniform_list(
            "package-results",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                this.rows
                    .get(range.clone())
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                    .map(|(offset, (name, version))| {
                        let index = range.start + offset;
                        let name = name.clone();
                        let version = version.clone();
                        if this.report && version.is_empty() {
                            return Label::new(format!("{name}  {version}"))
                                .size(LabelSize::Small)
                                .into_any_element();
                        }
                        ListItem::new(("package", index))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .w_full()
                                    .child(Label::new(name.clone()).truncate())
                                    .child(Label::new(version.clone()).color(Color::Muted)),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.name
                                    .update(cx, |field, cx| field.set_text(&name, window, cx));
                                this.version.update(cx, |field, cx| {
                                    if this.report
                                        && let Some((_, latest)) = version.split_once(" → ")
                                    {
                                        field.set_text(latest, window, cx)
                                    } else if this.search_results {
                                        field.set_text(&version, window, cx)
                                    } else {
                                        field.clear(window, cx)
                                    }
                                });
                                cx.notify();
                            }))
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0()
        .bg(colors.panel_background)
        .rounded_md()
        .p_2();
        frame
            .child(list)
            .child(
                div()
                    .id("package-status")
                    .max_h(rems(6.))
                    .overflow_y_scroll()
                    .child(Label::new(self.message.clone()).color(if self.failed {
                        Color::Error
                    } else {
                        Color::Muted
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("tree", language.translate("Dependency tree"))
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.prepare(Operation::Tree, cx)),
                            ),
                    )
                    .child(
                        Button::new(
                            "updates",
                            language.translate(if self.current.provider.jvm() {
                                "Check Maven Central"
                            } else {
                                "Available updates"
                            }),
                        )
                        .disabled(self.busy)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.prepare(Operation::Outdated, cx)),
                        ),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("close", language.translate("Close"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
    }
}

pub(super) fn edit_module_pom(
    text: String,
    name: &str,
    version: &str,
    remove: bool,
) -> Result<String> {
    let operation = if remove {
        Operation::Remove
    } else {
        Operation::Install
    };
    Ok(jvm::edit_declaration(Provider::Maven, operation, name, version, text, true)?.updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Operation::*;
    use Provider::*;

    #[test]
    fn arguments_are_package_names_not_paths_or_flags() -> Result<()> {
        for provider in [Pip, Npm, Go, Cargo] {
            for name in [
                "",
                "--help",
                "./demo",
                "../demo",
                "a;echo",
                "a b",
                "a@1",
                "https://example.org/a",
                "@a/../demo",
                "-e",
                "demo\nfile",
            ] {
                assert!(
                    provider.args(Install, name, "").is_err(),
                    "{provider:?} {name:?}"
                );
            }
            let name = if provider == Go {
                "example.org/demo"
            } else {
                "demo"
            };
            for version in ["--version", "file:../", "latest", "2 && echo", "1.2/3"] {
                assert!(provider.args(Update, name, version).is_err());
            }
            assert!(
                provider
                    .args(Remove, name, "2.0")?
                    .iter()
                    .all(|arg| !arg.contains("2.0"))
            );
        }
        assert!(
            Npm.args(Install, "@scope/demo", "1.2.3")?
                .contains(&"@scope/demo@1.2.3".into())
        );
        assert!(
            Pip.args(Update, "demo", "1.2")?
                .contains(&"demo==1.2".into())
        );
        assert_eq!(
            Go.args(Remove, "example.org/demo", "")?,
            ["get", "example.org/demo@none"]
        );
        assert_eq!(
            Cargo.args(Update, "demo", "1.2.3")?,
            ["update", "-p", "demo", "--precise", "1.2.3"]
        );
        Ok(())
    }

    #[test]
    fn package_versions() -> Result<()> {
        for (provider, operation, output, expected) in [
            (Pip, List, r#"[{"name":"demo","version":"1.0"}]"#, "1.0"),
            (
                Pip,
                Search,
                "demo (1.0)\nAvailable versions: 1.0, 0.1",
                "1.0",
            ),
            (
                Npm,
                List,
                r#"{"dependencies":{"demo":{"version":"1.2.3"}}}"#,
                "1.2.3",
            ),
            (
                Npm,
                Search,
                r#"[{"name":"demo","version":"1.2.3"}]"#,
                "1.2.3",
            ),
            (Cargo, List, "0root v0.1.0\n1demo v1.2.3 (*)", "1.2.3"),
            (Cargo, Search, "demo = \"1.2.3\" # sample", "1.2.3"),
            (Go, List, "demo v1.2.3", "v1.2.3"),
            (Go, Search, "demo v0.2.0 v1.2.3", "v1.2.3"),
        ] {
            assert_eq!(
                provider.parse(operation, output)?.first(),
                Some(&("demo".to_owned(), expected.to_owned()))
            );
        }
        assert!(Npm.parse(List, "invalid").is_err());
        Ok(())
    }

    #[test]
    fn classic_outdated_report() -> Result<()> {
        use reports::yarn_outdated;
        let warning = "(node:200) [DEP0169] DeprecationWarning: `url.parse()` behavior is not standardized and prone to errors that have security implications. Use the WHATWG URL API instead. CVEs are not issued for `url.parse()` vulnerabilities.\n(Use `node --trace-deprecation ...` to show where the warning was created)\n";
        let report = r#"{"type":"info","data":"Color legend : "}
{"type":"table","data":{"head":["Package","Current","Wanted","Latest","Package Type","URL"],"body":[["is-number","6","6","7","dependencies",""]]}}"#;
        for stderr in ["", warning] {
            assert!(yarn_outdated(Some(0), "", stderr)?.is_empty());
            assert_eq!(yarn_outdated(Some(1), report, stderr)?.len(), 2);
        }
        for code in [None, Some(0), Some(2)] {
            assert!(yarn_outdated(code, report, warning).is_err());
        }
        for stderr in [
            "unexpected",
            "error",
            &format!("{warning}error"),
            &warning.replace("0169", "0000"),
        ] {
            assert!(yarn_outdated(Some(1), report, stderr).is_err());
        }
        for stdout in [
            "",
            "junk",
            &format!("{report}\n{{\"type\":\"error\"}}"),
            &report.replace("Package", "Other"),
            &report.replace("\"6\",", ""),
        ] {
            assert!(yarn_outdated(Some(1), stdout, warning).is_err());
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires local npm, Cargo and Go with cached fixture packages"]
    fn local_package_tools() -> Result<()> {
        use std::fs;
        let root = std::env::temp_dir().join(format!("ferron packages {}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/main.rs"), "fn main() {}")?;
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n",
        )?;
        fs::write(
            root.join("go.mod"),
            "module example.com/demo\n\ngo 1.24.0\n",
        )?;
        fs::write(
            root.join("package.json"),
            r#"{"name":"demo","private":true}"#,
        )?;
        let run = |provider: Provider,
                   operation: Operation,
                   name: &str,
                   version: &str|
         -> Result<Vec<(String, String)>> {
            let program = match provider {
                Npm => "npm",
                Go => "go",
                _ => "cargo",
            };
            let request = Request {
                target: Target {
                    directory: RelPath::empty_arc(),
                    id: WorktreeId::from_usize(1),
                    root: root.clone(),
                    provider,
                },
                operation,
                program: tool(program, None)?,
                args: provider.args(operation, name, version)?,
                edit: None,
                environment: [
                    ("npm_config_offline", "true"),
                    ("npm_config_registry", "https://registry.npmjs.org/"),
                    ("CARGO_NET_OFFLINE", "true"),
                    ("GOPROXY", "off"),
                    ("GOSUMDB", "off"),
                    ("GOWORK", "off"),
                ]
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
            };
            futures::executor::block_on(request.execute())
        };
        for (provider, name, first, second) in [
            (Npm, "semver", "7.7.4", "7.8.4"),
            (Cargo, "itoa", "1.0.18", "1.0.19"),
            (Go, "golang.org/x/sync", "v0.22.0", "v0.25.0"),
        ] {
            run(provider, Install, name, first)?;
            if provider != Cargo {
                assert!(
                    run(provider, List, "", "")?.contains(&(name.to_owned(), first.to_owned()))
                );
            }
            run(provider, Update, name, second)?;
            assert!(run(provider, List, "", "")?.contains(&(name.to_owned(), second.to_owned())));
            run(provider, Remove, name, "")?;
            assert!(run(provider, List, "", "")?.is_empty());
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    fn fixture(
        provider: Provider,
        operation: Operation,
        name: &str,
        version: &str,
    ) -> Result<Request> {
        Ok(Request {
            target: Target {
                directory: RelPath::empty_arc(),
                id: WorktreeId::from_usize(1),
                root: PathBuf::new(),
                provider,
            },
            operation,
            program: PathBuf::new(),
            args: provider.args(operation, name, version)?,
            environment: HashMap::default(),
            edit: None,
        })
    }

    #[test]
    fn jvm_manifest_roundtrip() -> Result<()> {
        for (provider, original) in [
            (
                Maven,
                r#"<project xmlns="http://maven.apache.org/POM/4.0.0"><modelVersion>4.0.0</modelVersion><!-- keep --></project>"#,
            ),
            (
                Gradle,
                "plugins { id 'java' }\n// keep\ndependencies {\n}\n",
            ),
            (GradleKts, "plugins { java }\n// keep\n"),
        ] {
            let change = |op, version, text| {
                jvm::edit(&fixture(provider, op, "org.example:demo", version)?, text)
            };
            let added = change(Install, "1.0", original.into())?.updated;
            assert!(change(Install, "1.1", added.clone()).is_err());
            assert!(change(Update, "2.0", added.replace("1.0", "${dynamic}")).is_err());
            let updated = change(Update, "2.0", added)?.updated;
            assert_eq!(
                jvm::list(provider, &updated)?,
                [("org.example:demo".into(), "2.0".into())]
            );
            let removed = change(Remove, "", updated)?.updated;
            assert!(removed.contains("keep"));
            assert!(jvm::list(provider, &removed)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn gradle_catalog_version() -> Result<()> {
        let catalog = "[versions]\ncore = '1.0' # keep\n[libraries]\ndemo = { module = 'org.example:demo', version.ref = 'core' }\n";
        let edit = jvm::edit_declaration(
            Catalog,
            Update,
            "org.example:demo",
            "2.0",
            catalog.into(),
            false,
        )?;
        assert_eq!(edit.updated, catalog.replace("1.0", "2.0"));
        let shared =
            format!("{catalog}other = {{ module = 'org.example:other', version.ref = 'core' }}");
        assert!(
            jvm::edit_declaration(Catalog, Update, "org.example:demo", "2.0", shared, false)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn maven_import_version() -> Result<()> {
        let pom = "<project><dependencyManagement><dependencies><dependency><groupId>org.example</groupId><artifactId>demo</artifactId><version>1.0</version><type>pom</type><scope>import</scope></dependency></dependencies></dependencyManagement></project>";
        let edit =
            jvm::edit_declaration(Maven, Update, "org.example:demo", "2.0", pom.into(), false)?;
        assert_eq!(edit.updated, pom.replace("1.0", "2.0"));
        Ok(())
    }

    #[test]
    fn extended_commands() -> Result<()> {
        for provider in [Pnpm, Yarn, Poetry, Uv, Maven, Gradle, GradleKts] {
            assert!(provider.args(Install, "../../escape", "1.0").is_err());
            assert!(!provider.args(Tree, "", "")?.is_empty());
        }
        assert_eq!(
            Poetry.args(Update, "demo", "")?,
            ["update", "demo", "--no-interaction"]
        );
        assert_eq!(Uv.args(Install, "demo", "1.0")?, ["add", "demo==1.0"]);
        assert_eq!(
            Yarn.parse(
                List,
                r#"{"type":"tree","data":{"trees":[{"name":"@org/demo@1.2.3"}]}}"#
            )?,
            [("@org/demo".into(), "1.2.3".into())]
        );
        assert_eq!(
            Pnpm.parse(List, r#"[{"dependencies":{"demo":{"version":"1.0"}}}]"#)?,
            [("demo".into(), "1.0".into())]
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires local package managers and registry access for test dependencies"]
    fn extended_package_tools() -> Result<()> {
        use std::fs;
        for (provider, program, name, first, second) in [
            (Pnpm, "pnpm", "is-number", "6.0.0", "7.0.0"),
            (Yarn, "yarn", "is-number", "6.0.0", "7.0.0"),
            (Uv, "uv", "idna", "3.9", "3.10"),
            (Poetry, "poetry", "idna", "3.9", "3.10"),
        ] {
            let root =
                std::env::temp_dir().join(format!("ferron {program} {}", std::process::id()));
            fs::create_dir(&root)?;
            let node = matches!(provider, Pnpm | Yarn);
            fs::write(
                root.join(provider.manifest()),
                if node {
                    r#"{"name":"demo","version":"1.0.0","private":true}"#
                } else {
                    "[project]\nname='demo'\nversion='1.0.0'\nrequires-python='>=3.10'\ndependencies=[]\n"
                },
            )?;
            let run = |op, version| -> Result<Vec<(String, String)>> {
                let mut request = fixture(provider, op, name, version)?;
                request.target.root = root.clone();
                request.program = tool(program, None)?;
                for (key, value) in [
                    ("npm_config_registry", "https://registry.npmjs.org/"),
                    ("YARN_REGISTRY", "https://registry.npmjs.org/"),
                    ("UV_DEFAULT_INDEX", "https://pypi.org/simple"),
                    ("UV_PYTHON_DOWNLOADS", "never"),
                ] {
                    if provider != Yarn || !key.starts_with("YARN_") {
                        request.environment.insert(key.into(), value.into());
                    }
                }
                futures::executor::block_on(request.execute())
                    .map_err(|error| anyhow::anyhow!("{provider:?} {op:?}: {error}"))
            };
            for (op, version) in [(Install, first), (Update, second)] {
                run(op, version)?;
                if op == Install && node {
                    assert!(
                        run(Search, "")?
                            .iter()
                            .any(|(package, version)| package == name && !version.is_empty())
                    );
                }
                if op == Install
                    && !(provider == Yarn && std::env::var_os("FER_YARN_BERRY").is_some())
                {
                    let updates = run(Outdated, "")?;
                    assert!(
                        updates.iter().any(|(line, _)| line.contains(name)),
                        "{provider:?}: {updates:?}"
                    );
                }
                let rows = run(List, "")?;
                assert!(
                    rows.contains(&(name.into(), version.into())),
                    "{provider:?} {rows:?}"
                );
                assert!(fs::read_to_string(root.join(provider.manifest()))?.contains(name));
            }
            assert!(run(Tree, "")?.iter().any(|(line, _)| line.contains(name)));
            run(Remove, "")?;
            assert!(!fs::read_to_string(root.join(provider.manifest()))?.contains(name));
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Maven, Gradle and cached dependencies"]
    fn jvm_dependency_tools() -> Result<()> {
        use std::fs;
        for provider in [Maven, Gradle, GradleKts] {
            let root =
                std::env::temp_dir().join(format!("ferron {provider:?} {}", std::process::id()));
            fs::create_dir(&root)?;
            let (program, source, name, version, transitive) = if provider == Maven {
                (
                    "mvn",
                    "<project><modelVersion>4.0.0</modelVersion><groupId>com.example</groupId><artifactId>demo</artifactId><version>1</version></project>",
                    "junit:junit",
                    "4.13.2",
                    "hamcrest",
                )
            } else {
                fs::write(root.join("settings.gradle"), "rootProject.name = 'demo'")?;
                (
                    "gradle",
                    "plugins { id(\"java\") }\nrepositories { mavenCentral() }\n",
                    "org.jetbrains.kotlin:kotlin-stdlib",
                    "2.3.20",
                    "annotations",
                )
            };
            let added = jvm::edit(&fixture(provider, Install, name, version)?, source.into())?;
            fs::write(root.join(provider.manifest()), added.updated)?;
            let mut request = fixture(provider, Tree, "", "")?;
            request.target.root = root.clone();
            request.program = tool(program, None)?;
            request.args.insert(0, "--offline".into());
            let rows = futures::executor::block_on(request.execute())?;
            assert!(
                rows.iter().any(|(line, _)| line.contains(transitive)),
                "{provider:?}: {rows:?}"
            );
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn registry_versions_and_safe_edits() -> Result<()> {
        let client = http_client::FakeHttpClient::create(|request| async move {
            let response = match request.uri().path() {
                "/maven2/org/example/demo/maven-metadata.xml" => {
                    "<metadata><versioning><versions><version>1.0</version><version>1.3</version></versions></versioning></metadata>"
                }
                "/pypi/demo/json" => r#"{"info":{"version":"1.3"}}"#,
                "/demo/latest" => r#"{"version":"1.3"}"#,
                _ => anyhow::bail!("unexpected path"),
            };
            Ok(http_client::Response::builder()
                .status(200)
                .body(response.into())?)
        });
        for provider in [Pnpm, Yarn, Poetry, Uv, Maven, Gradle, GradleKts] {
            let name = if provider.jvm() {
                "org.example:demo"
            } else {
                "demo"
            };
            let request = fixture(provider, Search, name, "")?;
            let rows = futures::executor::block_on(reports::registry(&request, client.as_ref()))?;
            assert_eq!(rows.first(), Some(&(name.to_owned(), "1.3".into())));
        }
        let request = fixture(GradleKts, Install, "org.example:demo", "1.3")?;
        assert!(
            jvm::edit(
                &request,
                "dependencies {\n implementation(libs.example)\n}\n".into()
            )
            .is_err()
        );
        let commented = "dependencies {\n/*\n implementation(\"org.example:demo:1.0\")\n*/\n}\n";
        assert!(jvm::list(GradleKts, commented)?.is_empty());
        Ok(())
    }
}
