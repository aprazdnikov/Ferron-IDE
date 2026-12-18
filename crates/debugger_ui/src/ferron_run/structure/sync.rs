use super::*;
use crate::ferron_run::build::{Step, System};
use crate::ferron_run::new_project::tool;
use anyhow::{Result, ensure};
use collections::HashMap;
use project::{PathChange, WorktreeId};
use std::path::Path;
use ui::CommonAnimationExt;
use workspace::{Toast, ferron::ReloadProject, notifications::NotificationId};

#[derive(Default)]
pub(super) struct Tracker {
    revisions: HashMap<WorktreeId, u64>,
    pending: HashMap<WorktreeId, Arc<RelPath>>,
    running: Option<WorktreeId>,
    results: HashMap<WorktreeId, (Arc<RelPath>, Result<(), String>)>,
}

fn tracked(path: &RelPath) -> bool {
    path.file_name().is_some_and(|name| {
        detection::marker(name) || matches!(name, "gradle.properties" | "libs.versions.toml")
    }) && !path.as_unix_str().split('/').any(|part| {
        matches!(
            part,
            "node_modules" | ".git" | ".gradle" | "target" | ".venv"
        )
    })
}

impl Tracker {
    pub(super) fn generation(&self, id: WorktreeId) -> u64 {
        self.revisions.get(&id).copied().unwrap_or_default()
    }
    pub(super) fn acknowledge(&mut self, id: WorktreeId, generation: u64) {
        if self.generation(id) == generation {
            self.pending.remove(&id);
        }
    }
    pub(super) fn preferred(
        &self,
        page: Page,
        workspace: &Workspace,
        cx: &App,
    ) -> Option<Entity<Worktree>> {
        if page != Page::Sync {
            return None;
        }
        workspace.visible_worktrees(cx).find(|tree| {
            self.pending.contains_key(&tree.read(cx).id())
                || self.running == Some(tree.read(cx).id())
        })
    }
}

fn notify(workspace: &mut Workspace, message: &'static str, cx: &mut Context<Workspace>) {
    let toast = Toast::new(
        NotificationId::unique::<ReloadProject>(),
        UiLanguage::label(cx, message),
    )
    .on_click(UiLanguage::label(cx, "Project sync"), |window, cx| {
        window.dispatch_action(Box::new(ReloadProject), cx)
    })
    .autohide();
    workspace.show_toast(toast, cx);
}

pub(super) fn watch(workspace: &Workspace, cx: &mut Context<Workspace>) -> Entity<Tracker> {
    let tracker = cx.new(|_| Tracker::default());
    cx.subscribe(workspace.project(), {
        let tracker = tracker.clone();
        move |workspace, project, event, cx| {
            if let project::Event::WorktreeRemoved(id) = event {
                tracker.update(cx, |state, _| {
                    state.pending.remove(id);
                    state.revisions.remove(id);
                    state.results.remove(id);
                });
                return;
            }
            let project::Event::WorktreeUpdatedEntries(id, changes) = event else {
                return;
            };
            let Some((path, _, _)) = changes
                .iter()
                .find(|(path, _, change)| *change != PathChange::Loaded && tracked(path))
            else {
                return;
            };
            if !sdk::trusted(project.read(cx), cx)
                || !workspace
                    .visible_worktrees(cx)
                    .any(|tree| tree.read(cx).id() == *id)
            {
                return;
            }
            let first = tracker.update(cx, |state, cx| {
                *state.revisions.entry(*id).or_default() += 1;
                if state.running != Some(*id) {
                    state.results.remove(id);
                }
                let first = state.pending.insert(*id, path.clone()).is_none();
                if first
                    && !workspace
                        .active_modal::<Structure>(cx)
                        .is_some_and(|view| view.read(cx).page == Page::Sync)
                {
                    cx.notify()
                }
                first && state.running != Some(*id)
            });
            if first
                && !workspace
                    .active_modal::<Structure>(cx)
                    .is_some_and(|view| view.read(cx).page == Page::Sync)
            {
                notify(workspace, "Build files changed", cx)
            }
        }
    })
    .detach();
    tracker
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Build {
    Cargo,
    Npm,
    Pnpm,
    Yarn,
    Maven,
    Gradle,
}

impl Build {
    fn system(self) -> System {
        match self {
            Self::Npm => System::Npm,
            Self::Pnpm => System::Pnpm,
            Self::Yarn => System::Yarn,
            Self::Maven => System::Maven,
            Self::Gradle => System::Gradle,
            Self::Cargo => System::Cargo,
        }
    }
    fn command(self) -> (&'static str, &'static [&'static str], sdk::Kind) {
        match self {
            Self::Cargo => ("cargo", &["fetch"], sdk::Kind::Rust),
            Self::Pnpm => ("pnpm", &["install", "--ignore-scripts"], sdk::Kind::Node),
            Self::Yarn => ("yarn", &["install", "--mode=skip-build"], sdk::Kind::Node),
            Self::Npm => (
                "npm",
                &["install", "--ignore-scripts", "--no-audit", "--no-fund"],
                sdk::Kind::Node,
            ),
            Self::Maven => ("mvn", &["-B", "dependency:resolve"], sdk::Kind::Java),
            Self::Gradle => (
                "gradle",
                &["dependencies", "--write-locks"],
                sdk::Kind::Java,
            ),
        }
    }
    fn wrapper(self) -> Option<&'static str> {
        match self {
            Self::Maven => Some(if cfg!(windows) { "mvnw.cmd" } else { "mvnw" }),
            Self::Gradle => Some(if cfg!(windows) {
                "gradlew.bat"
            } else {
                "gradlew"
            }),
            _ => None,
        }
    }
    fn inputs(self) -> &'static [&'static str] {
        match self {
            Self::Cargo => &["Cargo.toml", "Cargo.lock"],
            Self::Pnpm => &["package.json", "pnpm-lock.yaml"],
            Self::Yarn => &["package.json", "yarn.lock", ".yarnrc.yml"],
            Self::Npm => &["package.json", "package-lock.json", "npm-shrinkwrap.json"],
            Self::Maven => &["pom.xml"],
            Self::Gradle => &[
                "build.gradle",
                "build.gradle.kts",
                "settings.gradle",
                "settings.gradle.kts",
                "gradle.lockfile",
            ],
        }
    }
    fn plan(self, root: &Path, manifest: &RelPath, selected: Option<PathBuf>) -> Result<Step> {
        let (name, args, kind) = self.command();
        let file = root.join(manifest.as_std_path());
        ensure!(
            file.is_file()
                && !file.is_symlink()
                && self
                    .inputs()
                    .iter()
                    .all(|input| !root.join(input).is_symlink()),
            "Cannot edit linked or read-only manifests"
        );
        if matches!(self, Self::Npm | Self::Pnpm | Self::Yarn) {
            ensure!(
                System::node(root)? == self.system(),
                "Use the package manager selected by the project"
            );
        }
        let mut environment = HashMap::default();
        if let Some(path) = &selected {
            ensure!(path.is_file(), "SDK unavailable: {}", path.display());
            kind.set_env(path, &mut environment)?;
        }
        let program = match self
            .wrapper()
            .map(|name| root.join(name))
            .filter(|file| file.is_file())
        {
            Some(wrapper) => {
                ensure!(
                    !wrapper.is_symlink(),
                    "Cannot edit linked or read-only manifests"
                );
                wrapper
            }
            None => tool(name, selected.as_deref().and_then(Path::parent))?,
        };
        Ok(Step {
            program: program.to_string_lossy().into_owned(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: PathBuf::new(),
            env: environment.into_iter().collect(),
        })
    }
}

impl Structure {
    pub(super) fn sync_updated(&mut self, cx: &mut Context<Self>) {
        let id = self.tree.read(cx).id();
        let tracker = self.tracker.read(cx);
        if (matches!(self.page, Page::Detection | Page::Setup)
            || (self.page == Page::Sync && tracker.results.contains_key(&id)))
            && !self.busy
            && tracker.running.is_none()
            && tracker.pending.contains_key(&id)
        {
            self.select(self.tree.clone(), cx);
        }
        cx.notify();
    }

    fn start_sync(&mut self, build: Build, manifest: Arc<RelPath>, cx: &mut Context<Self>) {
        let id = self.tree.read(cx).id();
        if self.busy || self.tracker.read(cx).running.is_some() {
            return;
        }
        let project = self.project.read(cx);
        let check = || -> Result<_> {
            ensure!(
                sdk::trusted(project, cx)
                    && project.worktree_for_id(id, cx).as_ref() == Some(&self.tree)
                    && self.tree.read(cx).abs_path().as_ref() == self.root,
                "Choose a trusted local folder"
            );
            ensure!(
                !self.tracker.read(cx).pending.contains_key(&id) && self.issues.is_empty(),
                "Reload before syncing"
            );
            for buffer in project.opened_buffers(cx) {
                let buffer = buffer.read(cx);
                if let Some(file) = project::File::from_dyn(buffer.file())
                    && file.worktree_id(cx) == id
                    && tracked(&file.path)
                {
                    ensure!(
                        !buffer.is_dirty() && !buffer.has_conflict(),
                        "Save or revert the open configuration file first."
                    );
                }
            }
            ensure!(
                !project.is_read_only(cx),
                "Cannot edit linked or read-only manifests"
            );
            build.command().2.read(&self.root, cx)
        };
        let selected = match check() {
            Ok(value) => value,
            Err(error) => {
                self.error = UiLanguage::current(cx).translate(&error.to_string()).into();
                cx.notify();
                return;
            }
        };
        self.error.clear();
        let root = self.root.clone();
        let owner = self.workspace.clone();
        let tracker = self.tracker.clone();
        let tree = self.tree.clone();
        let input = manifest.clone();
        let (name, args, _) = build.command();
        let command = format!("{} {}", name, args.join(" "));
        let Some(workspace) = owner.upgrade() else {
            return;
        };
        let job = workspace.update(cx, |workspace, cx| {
            crate::ferron_run::build::sync(
                workspace,
                id,
                root,
                build.system(),
                command,
                move |root| build.plan(root, &input, selected),
                cx,
            )
        });
        let job = match job {
            Ok(job) => job,
            Err(error) => {
                self.error = UiLanguage::current(cx).translate(&error.to_string()).into();
                cx.notify();
                return;
            }
        };
        tracker.update(cx, |state, cx| {
            state.running = Some(id);
            state.results.remove(&id);
            cx.notify()
        });
        cx.spawn(async move |_, cx| {
            let result = job
                .await
                .map_err(|error| crate::ferron_run::build::redact(&format!("{error:#}")));
            // The process may finish before the filesystem watcher reports its lockfile.
            let paths = build
                .inputs()
                .iter()
                .filter_map(|name| RelPath::from_unix_str(name).ok().map(RelPath::into_arc))
                .collect();
            let refresh = tree.read_with(cx, |tree, _| {
                tree.as_local()
                    .map(|local| local.refresh_entries_for_paths(paths))
            });
            if let Some(mut refresh) = refresh {
                futures::StreamExt::next(&mut refresh).await;
            }
            let message = if result.is_ok() {
                "Sync completed"
            } else {
                "Sync failed"
            };
            tracker.update(cx, |state, cx| {
                state.running = None;
                state.results.insert(id, (manifest, result));
                cx.notify()
            });
            owner
                .update(cx, |workspace, cx| notify(workspace, message, cx))
                .log_err();
        })
        .detach();
    }

    pub(super) fn sync_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let language = UiLanguage::current(cx);
        let id = self.tree.read(cx).id();
        let state = self.tracker.read(cx);
        let running = state.running;
        let changed = state.pending.get(&id).cloned();
        let result = state.results.get(&id).cloned();
        let mut panel = v_flex().flex_1().min_h_0().gap_3();
        for change in self.detection_changes.iter().take(3) {
            panel = panel.child(
                Label::new(change.clone())
                    .color(Color::Accent)
                    .size(LabelSize::Small)
                    .truncate(),
            );
        }
        let status = if running == Some(id) {
            "Sync in progress…"
        } else if changed.is_some() {
            "Build files changed"
        } else if !self.issues.is_empty() {
            "Sync errors"
        } else if result.as_ref().is_some_and(|(_, result)| result.is_err()) {
            "Sync failed"
        } else if result.is_some() {
            "Sync completed"
        } else if self.busy {
            "Scanning…"
        } else {
            "Project reloaded"
        };
        let colors = cx.theme().colors().clone();
        let failed =
            !self.issues.is_empty() || result.as_ref().is_some_and(|(_, result)| result.is_err());
        let header = h_flex()
            .gap_2()
            .child(
                Icon::new(if running == Some(id) {
                    IconName::LoadCircle
                } else if failed {
                    IconName::XCircle
                } else if changed.is_some() {
                    IconName::Warning
                } else {
                    IconName::Check
                })
                .color(if failed {
                    Color::Error
                } else if changed.is_some() {
                    Color::Warning
                } else {
                    Color::Success
                })
                .when(running == Some(id), |icon| icon.with_rotate_animation(2)),
            )
            .child(Label::new(language.translate(status)))
            .child(div().flex_1())
            .when(!self.nested.is_empty(), |header| {
                header.child(
                    Label::new(format!(
                        "{} ({})",
                        language.translate("Modules"),
                        self.nested.len()
                    ))
                    .color(Color::Muted),
                )
            })
            .child(
                Button::new("reload-project", language.translate("Reload Project"))
                    .start_icon(Icon::new(IconName::RotateCw).size(IconSize::Small))
                    .style(ButtonStyle::Outlined)
                    .size(ButtonSize::Large)
                    .disabled(self.busy || running.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.select(this.tree.clone(), cx))),
            );
        panel = panel.child(header);
        if let Some(path) = changed {
            panel = panel.child(Label::new(path.as_unix_str().to_string()).truncate());
        }
        panel = panel
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Label::new(language.translate("Sync dependencies"))
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(div().flex_1().h(px(1.)).bg(colors.border)),
            )
            .child(
                Label::new(language.translate(
                    "Commands may download dependencies, run project code and update lockfiles.",
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            );
        let tree = self.tree.read(cx);
        let present = |name: &str| {
            RelPath::from_unix_str(name)
                .ok()
                .filter(|path| {
                    tree.entry_for_path(path)
                        .is_some_and(|entry| !entry.is_external && !entry.is_dir())
                })
                .map(RelPath::into_arc)
        };
        let mut commands = Vec::new();
        let node = if self.node == Some(System::Pnpm) || present("pnpm-lock.yaml").is_some() {
            Build::Pnpm
        } else if self.node == Some(System::Yarn)
            || present("yarn.lock").is_some()
            || present(".yarnrc.yml").is_some()
        {
            Build::Yarn
        } else {
            Build::Npm
        };
        for build in [Build::Cargo, node, Build::Maven, Build::Gradle] {
            if let Some(path) = build
                .inputs()
                .iter()
                .filter(|name| tracked_manifest(name))
                .find_map(|name| present(name))
            {
                let (name, args, _) = build.command();
                let program = build
                    .wrapper()
                    .filter(|name| present(name).is_some())
                    .unwrap_or(name);
                commands.push((build, path, format!("{} {}", program, args.join(" "))));
            }
        }
        if commands.is_empty() {
            panel = panel.child(
                Label::new(language.translate("No supported root manifest")).color(Color::Muted),
            );
        }
        for (index, (build, path, command)) in commands.into_iter().enumerate() {
            panel = panel.child(
                h_flex()
                    .bg(colors.panel_background)
                    .p_2()
                    .rounded_md()
                    .gap_2()
                    .child(Icon::new(IconName::Terminal).color(Color::Muted))
                    .child(div().flex_1().child(Label::new(command).truncate()))
                    .child(
                        Button::new(("sync-run", index), language.translate("Run command"))
                            .style(ButtonStyle::Outlined)
                            .disabled(
                                self.busy
                                    || running.is_some()
                                    || !self.issues.is_empty()
                                    || state.pending.contains_key(&id),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start_sync(build, path.clone(), cx)
                            })),
                    ),
            );
        }
        let mut errors = self
            .issues
            .iter()
            .map(|issue| (issue.path.clone(), issue.message.clone()))
            .collect::<Vec<_>>();
        if let Some((path, Err(message))) = result {
            errors.push((Some(path), language.translate(&message).into()));
        }
        if !errors.is_empty() {
            panel = panel.child(
                h_flex()
                    .gap_3()
                    .child(
                        Label::new(format!(
                            "{} ({})",
                            language.translate("Problems"),
                            errors.len()
                        ))
                        .weight(FontWeight::SEMIBOLD),
                    )
                    .child(div().flex_1().h(px(1.)).bg(colors.border)),
            );
            let mut list = v_flex()
                .id("sync-errors")
                .overflow_y_scroll()
                .flex_1()
                .gap_2();
            for (index, (path, message)) in errors.into_iter().enumerate() {
                let detail = if let Some(path) = &path {
                    message
                        .strip_prefix(path.as_unix_str())
                        .unwrap_or(&message)
                        .trim_start_matches(": ")
                        .trim_start_matches("Invalid manifest: ")
                } else {
                    &message
                };
                let detail = if matches!(language, UiLanguage::Russian)
                    && let Some(position) =
                        detail.strip_prefix("EOF while parsing an object at line ")
                {
                    format!(
                        "Объект JSON не завершён. Строка {}",
                        position.replace(" column ", ", столбец ")
                    )
                } else {
                    detail.to_owned()
                };
                if let Some(path) = path {
                    list = list.child(
                        Button::new(("sync-file", index), path.as_unix_str().to_owned())
                            .start_icon(Icon::new(IconName::FileCode).size(IconSize::Small))
                            .color(Color::Accent)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let path = path.clone();
                                this.launch(window, cx, move |workspace, tree, window, cx| {
                                    workspace
                                        .open_path(
                                            ProjectPath {
                                                worktree_id: tree.read(cx).id(),
                                                path,
                                            },
                                            None,
                                            true,
                                            window,
                                            cx,
                                        )
                                        .detach_and_notify_err(workspace.weak_handle(), window, cx)
                                });
                            })),
                    );
                }
                list = list.child(
                    h_flex()
                        .gap_2()
                        .pl_3()
                        .child(
                            Icon::new(IconName::XCircle)
                                .size(IconSize::Small)
                                .color(Color::Error),
                        )
                        .child(Label::new(detail)),
                );
            }
            panel = panel.child(list);
        }
        panel.into_any_element()
    }
}
fn tracked_manifest(name: &str) -> bool {
    matches!(
        name,
        "Cargo.toml"
            | "package.json"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "settings.gradle"
            | "settings.gradle.kts"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn build_inputs_and_generated_directories() -> Result<()> {
        for path in [
            "app/package.json",
            "Cargo.lock",
            "mobile/settings.gradle.kts",
            "child/pom.xml",
            "gradle/libs.versions.toml",
        ] {
            assert!(tracked(RelPath::from_unix_str(path)?));
        }
        for path in [
            "node_modules/demo/package.json",
            "target/tmp/Cargo.toml",
            "app/src/main.rs",
            ".gradle/build.gradle",
        ] {
            assert!(!tracked(RelPath::from_unix_str(path)?));
        }
        Ok(())
    }
    #[test]
    fn changes_during_reload_remain_pending() -> Result<()> {
        let mut state = Tracker::default();
        let id = WorktreeId::from_usize(1);
        state.revisions.insert(id, 2);
        state
            .pending
            .insert(id, RelPath::from_unix_str("Cargo.toml")?.into_arc());
        state.acknowledge(id, 1);
        assert!(state.pending.contains_key(&id));
        state.acknowledge(id, 2);
        assert!(state.pending.is_empty());
        Ok(())
    }
    #[test]
    fn synchronization_commands() {
        assert_eq!(Build::Cargo.command().1, ["fetch"]);
        assert!(Build::Pnpm.command().1.contains(&"--ignore-scripts"));
        assert!(Build::Yarn.command().1.contains(&"--mode=skip-build"));
        assert!(Build::Npm.command().1.contains(&"--ignore-scripts"));
        assert!(Build::Gradle.command().1.contains(&"--write-locks"));
        assert!(Build::Maven.command().1.contains(&"dependency:resolve"));
    }

    #[test]
    fn offline_cargo_sync() -> Result<()> {
        use std::fs;
        let root = std::env::temp_dir().join(format!("ferron-sync-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            fs::create_dir(root.join("src"))?;
            fs::write(root.join("src/main.rs"), "fn main() {}")?;
            fs::write(
                root.join("Cargo.toml"),
                "[package]\nname='offline_sync'\nversion='1.0.0'\nedition='2021'\n",
            )?;
            let command = Build::Cargo.plan(&root, RelPath::from_unix_str("Cargo.toml")?, None)?;
            let mut process = util::command::new_command(command.program);
            process
                .args(command.args)
                .envs(command.env)
                .env("CARGO_NET_OFFLINE", "true");
            futures::executor::block_on(sdk::execute(process, &root))?;
            assert!(fs::read_to_string(root.join("Cargo.lock"))?.contains("offline_sync"));
            fs::write(root.join("package.json"), r#"{"packageManager":"pnpm@9"}"#)?;
            assert!(
                Build::Npm
                    .plan(&root, RelPath::from_unix_str("package.json")?, None)
                    .is_err()
            );
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
