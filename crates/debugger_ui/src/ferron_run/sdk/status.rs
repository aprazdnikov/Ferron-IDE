use super::*;
use editor::Editor;
use gpui::{Global, Subscription, Task, WeakEntity};
use language::{Buffer, BufferEvent};
use project::{toolchain_store::ToolchainStoreEvent, trusted_worktrees::TrustedWorktreesEvent};
use settings::Settings as _;
use ui::Tooltip;
use util::rel_path::RelPath;
use workspace::{HideStatusItem, StatusBarSettings, StatusItemView, item::ItemHandle};

pub(in crate::ferron_run) struct SdkChanged;
impl Global for SdkChanged {}

pub(super) struct Choice {
    source: &'static str,
    pub(super) path: Option<PathBuf>,
    missing: bool,
}

impl Choice {
    fn new(source: &'static str, path: PathBuf) -> Self {
        Self {
            source,
            missing: !path.is_file(),
            path: Some(path),
        }
    }
}

pub(super) fn fallback(kind: Kind, root: &Path, directory: &Path) -> Choice {
    if kind == Kind::Python {
        for parent in directory
            .ancestors()
            .take_while(|folder| folder.starts_with(root))
        {
            for name in [".venv", "venv", "env"] {
                let path = python_in(&parent.join(name));
                if path.is_file() {
                    return Choice::new("Environment", path);
                }
            }
        }
    }
    let variables: &[&str] = match kind {
        Kind::Python => &["VIRTUAL_ENV", "CONDA_PREFIX"],
        Kind::Java => &["JAVA_HOME"],
        Kind::Go => &["GOROOT"],
        _ => &[],
    };
    for variable in variables {
        if let Some(home) = env::var_os(variable)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            && let Ok(path) = normalize(kind, home)
        {
            return Choice::new("Environment", path);
        }
    }
    if let Some(paths) = env::var_os("PATH") {
        for folder in env::split_paths(&paths).filter(|path| path.is_absolute()) {
            let path = executable(&folder, kind.binary());
            if path.is_file() {
                return Choice::new("System", path);
            }
            if kind == Kind::Python {
                let path = executable(&folder, "python3");
                if path.is_file() {
                    return Choice::new("System", path);
                }
            }
        }
    }
    Choice {
        source: "SDK not found",
        path: None,
        missing: true,
    }
}

struct Status {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    buffer: Option<(WeakEntity<Buffer>, Subscription)>,
    pending: Option<Task<()>>,
    current: Option<(ProjectPath, Kind, Choice)>,
}

pub(super) fn install(workspace: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !workspace.project().read(cx).is_local() {
        return;
    }
    let item = cx.new(|cx: &mut Context<Status>| {
        cx.observe_global::<SdkChanged>(|this, cx| this.refresh(cx))
            .detach();
        if let Some(store) = workspace.project().read(cx).toolchain_store() {
            cx.subscribe(&store, |this, _, _: &ToolchainStoreEvent, cx| {
                this.refresh(cx)
            })
            .detach();
        }
        if let Some(trust) = TrustedWorktrees::try_get_global(cx) {
            cx.subscribe(&trust, |this, _, _: &TrustedWorktreesEvent, cx| {
                this.refresh(cx)
            })
            .detach();
        }
        Status {
            workspace: workspace.weak_handle(),
            project: workspace.project().clone(),
            buffer: None,
            pending: None,
            current: None,
        }
    });
    workspace
        .status_bar()
        .update(cx, |bar, cx| bar.add_right_item(item, window, cx));
}

impl Status {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        self.current = None;
        cx.notify();
        let project = self.project.read(cx);
        if !trusted(project, cx) {
            return;
        }
        let Some(buffer) = self
            .buffer
            .as_ref()
            .and_then(|(buffer, _)| buffer.upgrade())
        else {
            return;
        };
        let Some(file) = buffer.read(cx).project_path(cx) else {
            return;
        };
        let language = buffer.read(cx).language().map(|language| language.name());
        let kind = match language.as_ref().map(|name| name.as_ref()) {
            Some("Python") => Kind::Python,
            Some("Rust") => Kind::Rust,
            Some("Go") => Kind::Go,
            Some("Java" | "Kotlin" | "Groovy") => Kind::Java,
            Some("TypeScript" | "JavaScript" | "TSX" | "JSX" | "Vue" | "Svelte") => Kind::Node,
            Some("Plain Text") | None => {
                let Some(kind) = KINDS
                    .into_iter()
                    .find(|kind| kind.handles(file.path.as_unix_str()))
                else {
                    return;
                };
                kind
            }
            _ if matches!(
                file.path.as_unix_str().rsplit('/').next(),
                Some("go.mod" | "go.work")
            ) =>
            {
                Kind::Go
            }
            _ => return,
        };
        let Some(tree) = project.worktree_for_id(file.worktree_id, cx) else {
            return;
        };
        let tree = tree.read(cx);
        let root = tree.abs_path();
        let Some(parent) = file.path.parent() else {
            return;
        };
        let directory = tree.absolutize(parent);
        let markers: &[&str] = match kind {
            Kind::Python => &["pyproject.toml", "requirements.txt", "setup.py"],
            Kind::Java => &[
                "pom.xml",
                "build.gradle",
                "build.gradle.kts",
                "settings.gradle",
                "settings.gradle.kts",
            ],
            Kind::Go => &["go.mod", "go.work"],
            Kind::Rust => &["Cargo.toml"],
            Kind::Node => &["package.json"],
        };
        let module = parent
            .ancestors()
            .find(|folder| {
                markers.iter().any(|name| {
                    RelPath::from_unix_str(name)
                        .is_ok_and(|name| tree.entry_for_path(&folder.join(name)).is_some())
                })
            })
            .unwrap_or(RelPath::empty());
        let mut target = ProjectPath {
            worktree_id: file.worktree_id,
            path: module.into(),
        };
        let python = (kind == Kind::Python).then(|| {
            (
                project.active_toolchain(
                    ProjectPath {
                        worktree_id: file.worktree_id,
                        path: parent.into(),
                    },
                    "Python".into(),
                    cx,
                ),
                project.active_toolchain(
                    ProjectPath::root_path(file.worktree_id),
                    "Python".into(),
                    cx,
                ),
            )
        });
        let store = KeyValueStore::global(cx);
        self.pending = Some(cx.spawn(async move |this, cx| {
            let active = if let Some((selected, base)) = python {
                let selected = selected.await;
                let base = base.await;
                selected.map(|tool| {
                    let source = tool
                        .as_json
                        .get("ferron_sdk_scope")
                        .and_then(|value| value.as_str())
                        .map(|scope| {
                            if scope.is_empty() {
                                "Project"
                            } else {
                                "Module"
                            }
                        });
                    let inherited = base.is_some_and(|other| other.path == tool.path);
                    (source, inherited, PathBuf::from(tool.path.as_ref()))
                })
            } else {
                None
            };
            let result = cx
                .background_spawn(async move {
                    let choice = if let Some((source, inherited, path)) = active {
                        let source = source.unwrap_or_else(|| {
                            let detected = fallback(kind, &root, &directory);
                            if detected.path.as_ref().is_some_and(|candidate| {
                                candidate == &path
                                    || (detected.source == "System"
                                        && candidate
                                            .canonicalize()
                                            .is_ok_and(|resolved| resolved == path))
                            }) {
                                detected.source
                            } else if inherited {
                                "Project"
                            } else {
                                "Module"
                            }
                        });
                        Choice::new(source, path)
                    } else if let Some((folder, path)) = assignment(&root, &directory, |folder| {
                        Ok(store
                            .read_kvp(&kind.key(folder)?)?
                            .filter(|value| !value.is_empty())
                            .map(PathBuf::from))
                    })? {
                        let source = if folder == root.as_ref() {
                            "Project"
                        } else {
                            let relative = folder.strip_prefix(root.as_ref())?;
                            target.path = RelPath::new(relative, util::paths::PathStyle::local())?
                                .as_ref()
                                .into();
                            "Module"
                        };
                        Choice::new(source, path)
                    } else {
                        fallback(kind, &root, &directory)
                    };
                    anyhow::Ok((target, kind, choice))
                })
                .await;
            this.update(cx, |this, cx| {
                this.current = result.log_err();
                cx.notify();
            })
            .log_err();
        }));
    }
}

impl StatusItemView for Status {
    fn set_active_pane_item(
        &mut self,
        item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer = item
            .and_then(|item| item.downcast::<Editor>())
            .and_then(|editor| editor.read(cx).active_buffer(cx))
            .map(|buffer| {
                let subscription = cx.subscribe(&buffer, |this, _, event: &BufferEvent, cx| {
                    if matches!(
                        event,
                        BufferEvent::FileHandleChanged | BufferEvent::LanguageChanged(_)
                    ) {
                        this.refresh(cx);
                    }
                });
                (buffer.downgrade(), subscription)
            });
        self.refresh(cx);
    }
    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

impl Render for Status {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((location, kind, choice)) = &self.current else {
            return div().hidden();
        };
        if !StatusBarSettings::get_global(cx).active_language_button {
            return div().hidden();
        }
        let location = location.clone();
        let kind = *kind;
        let source = UiLanguage::label(cx, choice.source);
        let name = match kind {
            Kind::Java => "JDK",
            Kind::Rust => "rustc",
            _ => kind.title(),
        };
        let title = if choice.missing && choice.path.is_some() {
            format!("{} · {source}", UiLanguage::label(cx, "SDK unavailable"))
        } else if kind == Kind::Python {
            source.to_string()
        } else {
            format!("{name} · {source}")
        };
        let path = choice
            .path
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        div().child(
            Button::new("ferron-editor-sdk", title)
                .label_size(LabelSize::Small)
                .tooltip(Tooltip::text(format!(
                    "{} · {source}\n{path}",
                    UiLanguage::label(cx, "Interpreter / SDK…")
                )))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let project = this.project.read(cx);
                    if trusted(project, cx)
                        && let Some(tree) = project.worktree_for_id(location.worktree_id, cx)
                        && let Some(workspace) = this.workspace.upgrade()
                    {
                        workspace.update(cx, |workspace, cx| {
                            open(workspace, tree, location.clone(), kind, window, cx)
                        });
                    }
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closest_assignment_wins_and_never_escapes_the_worktree() -> Result<()> {
        let root = Path::new("workspace");
        let module = root.join("app");
        let read = |folder: &Path| {
            Ok(if folder == module {
                Some(PathBuf::from("local"))
            } else if folder == root {
                Some(PathBuf::from("shared"))
            } else {
                None
            })
        };
        assert_eq!(
            assignment(root, &module.join("src/nested"), read)?,
            Some((module.as_path(), PathBuf::from("local")))
        );
        assert_eq!(
            assignment(root, &root.join("library/src"), read)?,
            Some((root, PathBuf::from("shared")))
        );
        assert!(
            assignment(root, Path::new("workspace2/src"), |_| anyhow::bail!(
                "outside root"
            ))?
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn nearest_python_environment_precedes_system_without_running_it() -> Result<()> {
        let root = env::temp_dir().join(format!("ferron-status-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let module = root.join("app");
            for parent in [&root, &module] {
                let python = python_in(&parent.join(".venv"));
                std::fs::create_dir_all(python.parent().context("missing bin")?)?;
                std::fs::write(python, "")?;
            }
            let choice = fallback(Kind::Python, &root, &module.join("src"));
            assert_eq!(choice.source, "Environment");
            assert_eq!(choice.path, Some(python_in(&module.join(".venv"))));
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }
}
