mod model;
mod reports;
mod runner;
use super::{active_tree, sdk};
use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use futures::{SinkExt, StreamExt};
use gpui::{Action, Entity, EventEmitter, FocusHandle, Focusable, WeakEntity};
use model::Mode;
pub(super) use model::{Step, System};
use project::{Project, WorktreeId};
use runner::{Message, Spec, Stop};
use settings::UiLanguage;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use ui::{CommonAnimationExt, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    Panel, Workspace,
    dock::{DockPosition, PanelEvent},
    ferron::*,
    notifications::NotifyTaskExt,
};

#[derive(Default)]
struct Coverage {
    files: std::collections::BTreeMap<String, Vec<(u32, bool)>>,
    hits: usize,
    total: usize,
    stale: bool,
}
struct Entry {
    id: usize,
    tree: WorktreeId,
    spec: Spec,
    started: Instant,
    elapsed: f32,
    status: &'static str,
    stop: Option<Stop>,
    sdk_changed: bool,
    restart: bool,
    pending_trees: VecDeque<String>,
    output: VecDeque<String>,
    truncated: bool,
    failure: Option<(String, Option<i32>)>,
    stages: Vec<String>,
    tests: std::collections::BTreeMap<String, Vec<(String, bool)>>,
    failed: Vec<String>,
    coverage: Coverage,
    details: std::collections::BTreeMap<String, (String, Option<model::Location>)>,
    dependency_path: Vec<String>,
    paths: VecDeque<Option<Arc<str>>>,
    selected_path: Option<Arc<str>>,
}
struct Covered;
struct Uncovered;
struct Builds {
    marked: Option<(WeakEntity<editor::Editor>, gpui::Subscription)>,
    owner: WeakEntity<Workspace>,
    project: Entity<Project>,
    focus: FocusHandle,
    history: Vec<Entry>,
    sequence: usize,
    current: usize,
    systems: Vec<System>,
    system: Option<System>,
    tree: Option<WorktreeId>,
    module: String,
    error: String,
}
impl EventEmitter<PanelEvent> for Builds {}
impl Focusable for Builds {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Panel for Builds {
    fn persistent_name() -> &'static str {
        "FerronBuild"
    }
    fn panel_key() -> &'static str {
        "FerronBuild"
    }
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }
    fn position_is_valid(&self, p: DockPosition) -> bool {
        p == DockPosition::Bottom
    }
    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}
    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(310.)
    }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::ToolHammer)
    }
    fn icon_tooltip(&self, _: &Window, cx: &App) -> Option<&'static str> {
        Some(UiLanguage::label(cx, "Build"))
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleBuild)
    }
    fn activation_priority(&self) -> u32 {
        8
    }
}

fn dependency_history(workspace: &Workspace, cx: &App) -> workspace::ferron::DependencyPaths {
    workspace
        .panel::<Builds>(cx)
        .map(|panel| reports_for(&panel.read(cx).history))
        .unwrap_or_default()
}

fn refresh_after_sync(entry: &Entry, history: &[Entry]) -> VecDeque<String> {
    if entry.spec.mode != Mode::Sync || entry.status != "Succeeded" {
        return VecDeque::new();
    }
    let mut modules = history
        .iter()
        .filter(|previous| {
            previous.id < entry.id
                && previous.tree == entry.tree
                && previous.spec.system == entry.spec.system
                && previous.spec.root.starts_with(&entry.spec.root)
                && entry.spec.root.join(&previous.spec.module) == previous.spec.root
                && previous.spec.mode == Mode::Tree
                && previous.status == "Succeeded"
        })
        .map(|previous| previous.spec.module.clone())
        .collect::<Vec<_>>();
    modules.sort();
    modules.dedup();
    modules.into()
}

fn pending_after_build(
    history: &mut [Entry],
    id: usize,
    root: &std::path::Path,
) -> VecDeque<String> {
    let Some(entry) = history.iter().find(|entry| entry.id == id) else {
        return VecDeque::new();
    };
    if root.join(&entry.spec.module) != entry.spec.root || entry.status == "Stopped" {
        return VecDeque::new();
    }
    match entry.spec.mode {
        Mode::Sync => refresh_after_sync(entry, history),
        Mode::Tree => history
            .iter_mut()
            .find(|entry| entry.id == id)
            .map(|entry| std::mem::take(&mut entry.pending_trees))
            .unwrap_or_default(),
        _ => VecDeque::new(),
    }
}

fn reports_for(history: &[Entry]) -> workspace::ferron::DependencyPaths {
    let mut reports = workspace::ferron::DependencyPaths::new();
    for (index, entry) in history.iter().enumerate() {
        if entry.spec.mode != Mode::Tree || entry.status != "Succeeded" {
            continue;
        }
        // Spec.root is already the working directory of the selected module.
        let module = entry.spec.root.clone();
        let stale = history.iter().take(index).any(|newer| {
            newer.tree == entry.tree
                && newer.spec.system == entry.spec.system
                && match newer.spec.mode {
                    Mode::Sync => module.starts_with(&newer.spec.root),
                    Mode::Tree => module == newer.spec.root,
                    _ => false,
                }
        });
        let name = match entry.spec.system {
            System::Cargo => "Cargo.toml",
            System::Maven => "pom.xml",
            System::Gradle => "build.gradle",
            System::Npm | System::Pnpm | System::Yarn => "package.json",
            System::Go => "go.mod",
            System::Python => "pyproject.toml",
        };
        reports
            .entry((module, name))
            .or_insert_with(|| workspace::ferron::DependencyReport {
                stale,
                paths: match entry.spec.system {
                    System::Go => entry
                        .output
                        .iter()
                        .filter_map(|line| {
                            let (from, to) = line.split_once(' ')?;
                            (to.contains('@') && !to.contains(' '))
                                .then(|| Arc::from(format!("{from} → {to}")))
                        })
                        .collect(),
                    System::Python => entry
                        .output
                        .iter()
                        .filter(|line| {
                            line.split_whitespace().nth(1).is_some_and(|version| {
                                version.starts_with(|character: char| character.is_ascii_digit())
                            })
                        })
                        .map(|line| Arc::from(line.as_str()))
                        .collect(),
                    _ => entry.paths.iter().flatten().cloned().collect(),
                },
            });
    }
    reports
}

pub(super) fn init(cx: &mut App) {
    cx.set_global(workspace::ferron::DependencyHistory(dependency_history));
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        let owner = workspace.weak_handle();
        let project = workspace.project().clone();
        let panel = cx.new(|cx| Builds {
            marked: None,
            owner,
            project,
            focus: cx.focus_handle(),
            history: vec![],
            sequence: 0,
            current: 0,
            systems: vec![],
            system: None,
            tree: None,
            module: String::new(),
            error: String::new(),
        });
        cx.observe_global::<sdk::SdkChanged>({
            let panel = panel.downgrade();
            move |_, cx| {
                if let Some(panel) = panel.upgrade() {
                    panel.update(cx, |panel, cx| {
                        let project = panel.project.read(cx);
                        if !sdk::trusted(project, cx) {
                            return;
                        }
                        for entry in &mut panel.history {
                            if entry.stop.is_some() && entry.spec.mode != Mode::Sync {
                                entry.sdk_changed = sdk::restart::effective(
                                    project,
                                    entry.tree,
                                    entry.spec.system.kind(),
                                    &entry.spec.root,
                                    cx,
                                )
                                .log_err()
                                .is_some_and(|sdk| sdk != entry.spec.selected);
                            }
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.subscribe(workspace.project(), {
            let panel = panel.downgrade();
            move |_, _, event, cx| {
                let project::Event::WorktreeUpdatedEntries(tree, changes) = event else {
                    return;
                };
                if let Some(panel) = panel.upgrade()
                    && panel.read(cx).history.iter().any(|entry| {
                        entry.tree == *tree
                            && !entry.coverage.stale
                            && !entry.coverage.files.is_empty()
                    })
                {
                    panel.update(cx, |panel, cx| {
                        let mut invalidate = false;
                        for entry in &mut panel.history {
                            if entry.tree == *tree
                                && !entry.coverage.stale
                                && changes.iter().any(|(path, _, change)| {
                                    *change != project::PathChange::Loaded
                                        && entry.coverage.files.contains_key(path.as_unix_str())
                                })
                            {
                                invalidate |= entry.id == panel.current;
                                entry.coverage.stale = true;
                                cx.notify();
                            }
                        }
                        if invalidate {
                            panel.clear_marks(cx);
                        }
                    })
                }
            }
        })
        .detach();
        workspace.add_panel(panel, window, cx);
        workspace.register_action(
            |workspace, request: &workspace::ferron::RepeatHubTests, window, cx| {
                let Some(panel) = workspace.panel::<Builds>(cx) else {
                    return;
                };
                workspace.open_panel::<Builds>(window, cx);
                panel.update(cx, |this, cx| {
                    let project = this.project.read(cx);
                    let Some(entry) = this.history.iter().find(|entry| {
                        entry.id == request.entry
                            && entry.tree == request.tree
                            && entry.status == "Failed"
                            && !entry.failed.is_empty()
                    }) else {
                        this.error = "Project unavailable".into();
                        cx.notify();
                        return;
                    };
                    if !workspace::ferron::hub_enabled(cx)
                        || !sdk::trusted(project, cx)
                        || request.tests.is_empty()
                        || !request.tests.iter().all(|(index, label)| {
                            entry
                                .failed
                                .get(*index)
                                .is_some_and(|test| hub_line(test) == *label)
                        })
                        || entry.spec.root != request.directory
                        || request.directory.canonicalize().ok().as_ref()
                            != Some(&request.directory)
                        || !project
                            .worktree_for_id(request.tree, cx)
                            .is_some_and(|tree| {
                                tree.read(cx).abs_path().join(&entry.spec.module)
                                    == request.directory
                            })
                    {
                        this.error = "Choose a trusted local folder".into();
                        cx.notify();
                        return;
                    }
                    let destination = request.checkout.join(&entry.spec.module);
                    let Some((tree, module)) = project
                        .worktrees(cx)
                        .filter_map(|tree| {
                            let tree = tree.read(cx);
                            let root = tree.abs_path();
                            let relative = request.checkout.strip_prefix(root.as_ref()).ok()?;
                            if !relative.as_os_str().is_empty()
                                && (tree.id() != request.tree
                                    || !relative.starts_with(".agent-hub-worktrees")
                                    || relative.components().count() != 2)
                            {
                                return None;
                            }
                            if !tree.is_visible()
                                || destination.canonicalize().ok()? != destination
                                || !destination.is_dir()
                            {
                                return None;
                            }
                            Some((
                                tree.id(),
                                destination
                                    .strip_prefix(root.as_ref())
                                    .ok()?
                                    .to_str()?
                                    .to_owned(),
                            ))
                        })
                        .next()
                    else {
                        this.error = "Choose a trusted local folder".into();
                        cx.notify();
                        return;
                    };
                    if let Some(branch) = &request.branch
                        && !on_task_branch(&request.checkout, branch)
                    {
                        this.error = if matches!(UiLanguage::current(cx), UiLanguage::Russian) {
                            "Ветка задачи изменилась"
                        } else {
                            "Task branch changed"
                        }
                        .into();
                        cx.notify();
                        return;
                    }
                    let tests = request
                        .tests
                        .iter()
                        .filter_map(|(index, _)| entry.failed.get(*index).cloned())
                        .collect();
                    let rerun = (tree, entry.spec.system, tests, module);
                    this.start(Mode::Test, Some(rerun), cx);
                });
            },
        );
        workspace.register_action(|workspace, _: &BuildProject, window, cx| {
            show(workspace, Some(Mode::Build), window, cx)
        });
        workspace.register_action(|workspace, _: &RunProjectTests, window, cx| {
            show(workspace, Some(Mode::Test), window, cx)
        });
        workspace.register_action(|workspace, _: &ToggleBuild, window, cx| {
            show(workspace, None, window, cx)
        });
        let save = |workspace: &mut Workspace,
                    slot: &str,
                    window: &mut Window,
                    cx: &mut Context<Workspace>| {
            let Some(key) = super::storage_key(workspace, cx) else {
                return;
            };
            let focus =
                workspace
                    .focused_dock_position(window, cx)
                    .map(|position| match position {
                        DockPosition::Left => "left",
                        DockPosition::Right => "right",
                        DockPosition::Bottom => "bottom",
                    });
            let state = serde_json::to_string(
                &serde_json::json!({"focus":focus,"docks":workspace.capture_dock_state(window,cx)}),
            );
            let slot = slot.to_owned();
            let store = KeyValueStore::global(cx);
            cx.background_spawn(async move {
                store
                    .write_kvp(format!("layout:{slot}:{key}"), state?)
                    .await
            })
            .detach_and_notify_err(workspace.weak_handle(), window, cx);
        };
        let restore = |workspace: &mut Workspace,
                       slot: &str,
                       window: &mut Window,
                       cx: &mut Context<Workspace>| {
            let result = (|| -> Result<_> {
                let key = super::storage_key(workspace, cx).context("No project")?;
                let data = KeyValueStore::global(cx)
                    .read_kvp(&format!("layout:{slot}:{key}"))?
                    .context(UiLanguage::label(cx, "No saved layout"))?;
                let mut saved: serde_json::Value = serde_json::from_str(&data)?;
                let focus = saved
                    .get("focus")
                    .and_then(|value| value.as_str())
                    .map(str::to_owned);
                let state = saved
                    .get_mut("docks")
                    .map(serde_json::Value::take)
                    .unwrap_or(saved);
                Ok((serde_json::from_value(state)?, focus))
            })();
            match result {
                Ok((state, focus)) => {
                    workspace.set_dock_structure(state, window, cx);
                    let dock = match focus.as_deref() {
                        Some("left") => Some(workspace.left_dock()),
                        Some("right") => Some(workspace.right_dock()),
                        Some("bottom") => Some(workspace.bottom_dock()),
                        _ => None,
                    };
                    if let Some(panel) = dock
                        .map(|dock| dock.read(cx))
                        .filter(|dock| dock.is_open())
                        .and_then(|dock| dock.active_panel())
                    {
                        panel.activation_focus_handle(cx).focus(window, cx);
                    } else {
                        workspace.focus_center_pane(window, cx);
                    }
                }
                Err(error) => workspace.show_error(error, cx),
            }
        };
        workspace.register_action(move |workspace, _: &SaveLayout, window, cx| {
            save(workspace, "Edit", window, cx)
        });
        workspace.register_action(move |workspace, _: &RestoreLayout, window, cx| {
            restore(workspace, "Edit", window, cx)
        });
        workspace.register_action(move |workspace, _: &SaveRunLayout, window, cx| {
            save(workspace, "Run", window, cx)
        });
        workspace.register_action(move |workspace, _: &RestoreRunLayout, window, cx| {
            restore(workspace, "Run", window, cx)
        });
        workspace.register_action(move |workspace, _: &SaveDebugLayout, window, cx| {
            save(workspace, "Debug", window, cx)
        });
        workspace.register_action(move |workspace, _: &RestoreDebugLayout, window, cx| {
            restore(workspace, "Debug", window, cx)
        });
        workspace.register_action(|workspace, _: &ResetLayout, window, cx| {
            workspace.set_dock_structure(Default::default(), window, cx);
            workspace.focus_center_pane(window, cx);
        });
    })
    .detach();
}

fn show(
    workspace: &mut Workspace,
    mode: Option<Mode>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel::<Builds>(cx) else {
        return;
    };
    if mode.is_none() {
        workspace.toggle_panel_focus::<Builds>(window, cx);
    } else {
        workspace.open_panel::<Builds>(window, cx);
    }
    panel.update(cx, |this, cx| {
        this.error.clear();
        this.refresh(workspace, cx);
        if let Some(mode) = mode {
            this.start(mode, None, cx)
        }
        cx.notify();
    });
}

impl Builds {
    fn refresh(&mut self, workspace: &Workspace, cx: &App) {
        let tree = active_tree(workspace, cx);
        self.systems.clear();
        self.module.clear();
        if let Some(tree) = tree.as_ref() {
            let tree = tree.read(cx);
            let active = workspace
                .active_item(cx)
                .and_then(|item| item.project_path(cx))
                .filter(|path| path.worktree_id == tree.id());
            let mut directory = active.as_ref().and_then(|item| item.path.parent());
            loop {
                let prefix = directory.map(|path| path.as_unix_str()).unwrap_or_default();
                self.systems = System::detect(|file| {
                    let relative = if prefix.is_empty() {
                        file.to_owned()
                    } else {
                        format!("{prefix}/{file}")
                    };
                    RelPath::from_unix_str(&relative)
                        .ok()
                        .and_then(|path| tree.entry_for_path(path))
                        .is_some_and(|entry| !entry.is_external && !entry.is_dir())
                });
                if !self.systems.is_empty() || directory.is_none() {
                    self.module = prefix.to_owned();
                    break;
                }
                directory = directory.and_then(|path| path.parent());
            }
        }
        let id = tree.map(|tree| tree.read(cx).id());
        if self.tree != id
            || self
                .system
                .is_none_or(|system| !self.systems.contains(&system))
        {
            self.system = if self.systems.len() == 1 {
                self.systems.first().copied()
            } else {
                None
            };
        }
        self.tree = id;
    }
    fn append(&mut self, tree: WorktreeId, spec: Spec) -> usize {
        self.sequence += 1;
        self.current = self.sequence;
        if self.history.len() >= 25
            && let Some(i) = self.history.iter().rposition(|entry| entry.stop.is_none())
        {
            self.history.remove(i);
        }
        self.history.insert(0, Entry::new(self.current, tree, spec));
        self.current
    }
    fn start(
        &mut self,
        mode: Mode,
        rerun: Option<(WorktreeId, System, Vec<String>, String)>,
        cx: &mut Context<Self>,
    ) {
        self.start_with_pending(mode, rerun, &mut VecDeque::new(), cx);
    }

    fn start_with_pending(
        &mut self,
        mode: Mode,
        rerun: Option<(WorktreeId, System, Vec<String>, String)>,
        pending: &mut VecDeque<String>,
        cx: &mut Context<Self>,
    ) {
        self.error.clear();
        let result = (|| -> Result<_> {
            let project = self.project.read(cx);
            ensure!(sdk::trusted(project, cx), "Choose a trusted local folder");
            let (tree, system, failed, module) = if let Some(value) = rerun {
                value
            } else {
                (
                    self.tree.context("Choose a trusted local folder")?,
                    self.system.context(if self.systems.is_empty() {
                        "No supported build system"
                    } else {
                        "Choose a build system"
                    })?,
                    vec![],
                    self.module.clone(),
                )
            };
            ensure!(
                !self
                    .history
                    .iter()
                    .any(|entry| entry.tree == tree && entry.status == "Running"),
                "Build already running"
            );
            let root = project
                .worktree_for_id(tree, cx)
                .context("Project unavailable")?
                .read(cx)
                .abs_path()
                .to_path_buf();
            let root = root.join(&module);
            let selected = sdk::restart::effective(project, tree, system.kind(), &root, cx)?;
            Ok((
                tree,
                Spec {
                    module,
                    root,
                    system,
                    mode,
                    failed,
                    selected,
                },
            ))
        })();
        let (tree, spec) = match result {
            Err(error) => {
                self.error = error.to_string();
                cx.notify();
                return;
            }
            Ok(v) => v,
        };
        self.clear_marks(cx);
        let id = self.append(tree, spec.clone());
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(entry) = self.history.first_mut() {
            entry.pending_trees = std::mem::take(pending);
            entry.stop = Some(Stop(stop.clone()));
        }
        let (mut tx, rx) = futures::channel::mpsc::channel(256);
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move {
            if let Some(python) = python
                && let Some(toolchain) = python.await
            {
                spec.selected = Some(std::path::PathBuf::from(toolchain.path.to_string()));
            }
            let result = runner::run(&executor, spec, tx.clone(), stop).await;
            tx.send(Message::Done(result)).await.log_err();
        })
        .detach();
        self.listen(id, rx, cx);
    }
    fn completed(&mut self, id: usize, cx: &mut Context<Self>) {
        let completed = self
            .history
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| {
                (entry.status != "Stopped"
                    && matches!(entry.spec.mode, Mode::Test | Mode::Build | Mode::Coverage))
                .then(|| (entry.tree, entry.build_origin()))
            });
        self.publish_problems(completed, cx);
        let Some(entry) = self.history.iter().find(|entry| entry.id == id) else {
            return;
        };
        if entry.restart && entry.status == "Stopped" {
            let spec = &entry.spec;
            self.start(
                spec.mode,
                Some((
                    entry.tree,
                    spec.system,
                    spec.failed.clone(),
                    spec.module.clone(),
                )),
                cx,
            );
            return;
        }
        if !matches!(entry.spec.mode, Mode::Sync | Mode::Tree) {
            return;
        }
        let owner = self.owner.clone();
        cx.defer(move |cx| {
            if let Some(owner) = owner.upgrade() {
                owner.update(cx, |_, cx| {
                    cx.emit(workspace::ferron::DependencyReportsChanged)
                });
            }
        });
        let tree = entry.tree;
        let system = entry.spec.system;
        let Some(worktree) = self.project.read(cx).worktree_for_id(tree, cx) else {
            return;
        };
        let root = worktree.read(cx).abs_path();
        let mut pending = pending_after_build(&mut self.history, id, &root);
        while let Some(module) = pending.pop_front() {
            self.start_with_pending(
                Mode::Tree,
                Some((tree, system, vec![], module)),
                &mut pending,
                cx,
            );
        }
    }

    fn listen(
        &self,
        id: usize,
        rx: futures::channel::mpsc::Receiver<Message>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let mut batches = rx.ready_chunks(64);
            while let Some(messages) = batches.next().await {
                if this
                    .update(cx, |this, cx| {
                        if let Some(entry) = this.history.iter_mut().find(|entry| entry.id == id) {
                            for message in messages {
                                entry.update(message);
                            }
                            if entry.stop.is_none() {
                                this.completed(id, cx);
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
    fn clear_marks(&mut self, cx: &mut App) {
        if let Some((weak, _)) = self.marked.take()
            && let Some(editor) = weak.upgrade()
        {
            editor.update(cx, |editor, cx| {
                editor.clear_row_highlights::<Covered>();
                editor.clear_row_highlights::<Uncovered>();
                cx.notify();
            });
        }
    }

    fn mark_coverage(
        &mut self,
        id: usize,
        editor: Entity<editor::Editor>,
        file: &str,
        cx: &mut Context<Self>,
    ) {
        self.clear_marks(cx);
        let Some(entry) = self.history.iter_mut().find(|entry| {
            entry.id == id && entry.spec.mode == Mode::Coverage && !entry.coverage.stale
        }) else {
            return;
        };
        if editor.read(cx).buffer().read(cx).is_dirty(cx) {
            entry.coverage.stale = true;
            cx.notify();
            return;
        }
        editor.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let Some(rows) = entry.coverage.files.get(file) else {
                return;
            };
            for &(line, hit) in rows {
                let row = line.saturating_sub(1);
                if row > snapshot.max_point().row {
                    continue;
                }
                let start = snapshot.anchor_before(language::Point::new(row, 0));
                let end = snapshot
                    .anchor_before(language::Point::new(row + 1, 0).min(snapshot.max_point()));
                // Zed merges touching ranges of the same type, including their color.
                if hit {
                    editor.highlight_rows::<Covered>(
                        start..end,
                        |cx| cx.theme().status().success_background.opacity(0.28),
                        Default::default(),
                        cx,
                    );
                } else {
                    editor.highlight_rows::<Uncovered>(
                        start..end,
                        |cx| cx.theme().status().error_background.opacity(0.65),
                        Default::default(),
                        cx,
                    );
                }
            }
            cx.notify();
        });
        let subscription = cx.subscribe(&editor, move |this, _, event, cx| {
            if matches!(event, editor::EditorEvent::Edited { .. }) {
                if let Some(entry) = this.history.iter_mut().find(|entry| entry.id == id) {
                    entry.coverage.stale = true;
                }
                this.clear_marks(cx);
                cx.notify();
            }
        });
        self.marked = Some((editor.downgrade(), subscription));
    }

    fn jump(
        &self,
        id: WorktreeId,
        location: model::Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(path) = RelPath::from_unix_str(&location.file) else {
            return;
        };
        if !self
            .project
            .read(cx)
            .worktree_for_id(id, cx)
            .is_some_and(|tree| {
                tree.read(cx)
                    .entry_for_path(path)
                    .is_some_and(|e| !e.is_external && !e.is_dir())
            })
        {
            return;
        }
        let owner = self.owner.clone();
        let current = self.current;
        let panel = cx.weak_entity();
        let path = path.into_arc();
        window.defer(cx, move |window, cx| {
            owner
                .update(cx, |workspace, cx| {
                    let task = workspace.open_path((id, path), None, true, window, cx);
                    cx.spawn_in(window, async move |_, cx| {
                        if let Some(editor) = task.await?.downcast::<editor::Editor>() {
                            panel.update(cx, |this, cx| {
                                if this.current == current {
                                    this.mark_coverage(current, editor.clone(), &location.file, cx);
                                }
                            })?;
                            editor.update_in(cx, |editor, window, cx| {
                                editor.go_to_singleton_buffer_point(
                                    language::Point {
                                        row: location.row,
                                        column: location.column,
                                    },
                                    window,
                                    cx,
                                )
                            })?;
                        }
                        anyhow::Ok(())
                    })
                    .detach_and_notify_err(
                        workspace.weak_handle(),
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }
}
impl Entry {
    fn relative(&self, file: &str) -> String {
        if self.spec.module.is_empty() {
            file.to_owned()
        } else {
            format!("{}/{file}", self.spec.module)
        }
    }
    fn update(&mut self, message: Message) {
        self.elapsed = self.started.elapsed().as_secs_f32();
        match message {
            Message::FailedCommand(command, code) => self.failure = Some((command, code)),
            Message::TreeSystem(system) => self.spec.system = system,
            Message::Stage(title) => self.stages.push(title),
            Message::Finished(title, seconds) => {
                if let Some(stage) = self.stages.iter_mut().find(|stage| **stage == title) {
                    *stage = format!("{title}   {seconds:.2} s");
                }
            }
            Message::Coverage(file, hits, rows, stale) => {
                let total = rows.len();
                self.coverage.hits += hits;
                self.coverage.total += total;
                self.coverage.stale |= stale;
                self.coverage.files.insert(self.relative(&file), rows);
                self.stages.push(format!("{file}   {hits}/{total}"));
            }
            Message::TestDetail(name, time, location) => {
                self.details.insert(name, (time, location));
            }
            Message::Truncated => self.truncated = true,
            Message::Line(line) => {
                let line = redact(&line);
                if self.spec.system == System::Cargo
                    && self.spec.mode == Mode::Test
                    && let Some((thread, source)) = line.split_once(" panicked at ")
                    && let Some(name) = thread
                        .strip_prefix("thread '")
                        .and_then(|thread| thread.split_once('\''))
                        .map(|(name, _)| name)
                    && let Some(location) = model::location(source, &self.spec.root)
                {
                    let name = name.split_once(" (").map(|(name, _)| name).unwrap_or(name);
                    self.details
                        .entry(
                            name.rsplit_once("::")
                                .map(|(suite, test)| format!("{suite}#{test}"))
                                .unwrap_or_else(|| format!("cargo#{name}")),
                        )
                        .or_default()
                        .1 = Some(location);
                }

                if self.spec.mode == Mode::Test
                    && let Some((name, failed, duration)) = model::test_result(&line)
                {
                    if failed
                        && let Some(selector) = model::failed_selector(self.spec.system, name)
                        && !self.failed.contains(&selector)
                    {
                        self.failed.push(selector);
                    }
                    let (suite, case) = name
                        .split_once('#')
                        .or_else(|| name.rsplit_once("::"))
                        .unwrap_or((self.spec.system.program(), name));
                    if let Some(duration) = duration {
                        self.details.entry(format!("{suite}#{case}")).or_default().0 =
                            duration.to_owned();
                    }
                    self.tests
                        .entry(suite.to_owned())
                        .or_default()
                        .push((case.to_owned(), failed));
                }
                if self.spec.mode == Mode::Build
                    && self.spec.system == System::Cargo
                    && line.trim_start().starts_with("Compiling ")
                    && self.stages.len() < 100
                {
                    self.stages.push(format!(
                        "    {}",
                        line.trim_start().trim_start_matches("Compiling ")
                    ));
                }
                if self.spec.mode == Mode::Tree {
                    let path =
                        model::dependency_path(&mut self.dependency_path, &line).map(Arc::from);
                    if self.paths.len() >= 5000 {
                        self.paths.pop_front();
                    }
                    self.paths.push_back(path);
                }
                if self.output.len() >= 5000 {
                    self.output.pop_front();
                    self.truncated = true;
                }
                self.output.push_back(line);
            }
            Message::Done(result) => {
                self.status = if self
                    .stop
                    .as_ref()
                    .is_some_and(|stop| stop.0.load(Ordering::Acquire))
                {
                    "Stopped"
                } else if result.is_ok() {
                    "Succeeded"
                } else {
                    "Failed"
                };
                self.stop = None;
                if let Err(error) = result
                    && self.status != "Stopped"
                {
                    self.output.push_back(redact(&format!("{error:#}")));
                }
            }
        }
    }
}

pub(super) fn sync(
    workspace: &Workspace,
    tree: WorktreeId,
    root: std::path::PathBuf,
    system: System,
    command: String,
    plan: impl FnOnce(&std::path::Path) -> Result<Step> + Send + 'static,
    cx: &mut App,
) -> Result<gpui::Task<Result<()>>> {
    let panel = workspace
        .panel::<Builds>(cx)
        .context("Build panel unavailable")?;
    panel.update(cx, |this, cx| {
        ensure!(
            !this
                .history
                .iter()
                .any(|entry| entry.tree == tree && entry.status == "Running"),
            "Build already running"
        );
        let id = this.append(
            tree,
            Spec {
                module: String::new(),
                mode: Mode::Sync,
                root: root.clone(),
                system,
                selected: None,
                failed: vec![],
            },
        );
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(entry) = this.history.first_mut() {
            entry.stop = Some(Stop(stop.clone()));
            entry.output.push_back(command);
        }
        let (mut sender, receiver) = futures::channel::mpsc::channel(256);
        this.listen(id, receiver, cx);
        let timeout = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(300));
        let executor = cx.background_executor().clone();
        Ok(cx.background_spawn(async move {
            let work = async {
                let step = plan(&root)?;
                runner::execute(&executor, &root, step, sender.clone(), stop.clone(), None).await?;
                ensure!(!stop.load(Ordering::Acquire), "Stopped");
                Ok(())
            };
            let result: Result<()> = match futures::future::select(Box::pin(work), timeout).await {
                futures::future::Either::Left((result, _)) => result,
                _ => Err(anyhow::anyhow!("Sync timed out")),
            };
            sender
                .send(Message::Done(
                    result
                        .as_ref()
                        .map(|_| ())
                        .map_err(|error| anyhow::anyhow!("{error:#}")),
                ))
                .await
                .log_err();
            result
        }))
    })
}
impl Render for Builds {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = UiLanguage::current(cx);
        let colors = cx.theme().colors().clone();
        let mut bar = h_flex()
            .h(px(36.))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(Icon::new(IconName::ToolHammer).size(IconSize::Small));
        for system in self.systems.clone() {
            bar = bar.child(
                Button::new(system.program(), system.program())
                    .toggle_state(self.system == Some(system))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.system = Some(system);
                        this.error.clear();
                        cx.notify()
                    })),
            );
        }
        for mode in [
            Mode::Build,
            Mode::Test,
            Mode::Tree,
            Mode::Coverage,
            Mode::Group,
        ] {
            bar = bar.child(
                Button::new(mode.title(), lang.translate(mode.title())).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(owner) = this.owner.upgrade() {
                            this.refresh(owner.read(cx), cx);
                            this.start(mode, None, cx)
                        }
                    },
                )),
            );
        }
        let mut history = v_flex()
            .id("build-history")
            .w(px(315.))
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(colors.border_variant)
            .p_1();
        let mut body = v_flex()
            .min_w_0()
            .flex_1()
            .h_full()
            .bg(colors.editor_background);
        if self.history.is_empty() {
            body = body.child(
                div()
                    .p_3()
                    .child(Label::new(lang.translate("No builds yet")).color(Color::Muted)),
            );
        }
        for entry in &self.history {
            let id = entry.id;
            let tree = entry.tree;
            let selected = self.current == id;
            let (icon, color) = match entry.status {
                "Running" => (IconName::LoadCircle, Color::Accent),
                "Failed" => (IconName::XCircle, Color::Error),
                "Stopped" => (IconName::Stop, Color::Muted),
                _ => (IconName::Check, Color::Success),
            };
            let name = entry
                .spec
                .root
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            history = history.child(
                h_flex()
                    .id(("entry", id))
                    .h(px(28.))
                    .gap_2()
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |row| row.bg(colors.element_selected))
                    .child(
                        Icon::new(icon)
                            .color(color)
                            .size(IconSize::Small)
                            .when(entry.status == "Running", |icon| {
                                icon.with_rotate_animation(2)
                            }),
                    )
                    .child(
                        div().min_w_0().flex_1().child(
                            Label::new(format!(
                                "{}   {}",
                                lang.translate(entry.spec.mode.title()),
                                name
                            ))
                            .truncate(),
                        ),
                    )
                    .child(
                        Label::new(format!("{:.1} s", entry.elapsed))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.clear_marks(cx);
                        this.current = id;
                        cx.notify()
                    })),
            );
            if !selected {
                continue;
            }
            if entry.coverage.total > 0 {
                history = history.child(
                    div().pl_6().child(
                        Label::new(format!(
                            "{:.1}%   {}/{}",
                            100. * entry.coverage.hits as f64 / entry.coverage.total as f64,
                            entry.coverage.hits,
                            entry.coverage.total
                        ))
                        .color(if entry.coverage.stale {
                            Color::Warning
                        } else {
                            Color::Success
                        }),
                    ),
                );
            }
            for stage in &entry.stages {
                history = history.child(
                    div()
                        .pl_6()
                        .child(Label::new(stage.clone()).size(LabelSize::Small).truncate()),
                );
            }
            let mut case_index = 0usize;
            for (suite, cases) in &entry.tests {
                history =
                    history.child(div().pl_6().child(
                        Label::new(format!("{suite}  ·  {}", cases.len())).color(Color::Muted),
                    ));
                for (case, failed) in cases.iter().take(100) {
                    let (icon, color) = if *failed {
                        (IconName::XCircle, Color::Error)
                    } else {
                        (IconName::Check, Color::Success)
                    };
                    case_index += 1;
                    let detail = entry.details.get(&format!("{suite}#{case}"));
                    let location =
                        detail
                            .and_then(|(_, location)| location.clone())
                            .map(|mut location| {
                                location.file = entry.relative(&location.file);
                                location
                            });
                    history = history.child(
                        h_flex()
                            .id(("test", case_index))
                            .pl_8()
                            .gap_2()
                            .child(Icon::new(icon).color(color).size(IconSize::Small))
                            .child(Label::new(case.clone()).truncate())
                            .when_some(detail, |row, (time, _)| {
                                row.child(
                                    Label::new(time.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                            })
                            .when_some(location, |row, location| {
                                row.cursor_pointer().on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.jump(tree, location.clone(), window, cx)
                                    },
                                ))
                            }),
                    );
                }
            }
            bar = bar.child(div().flex_1());
            if let Some(stop) = &entry.stop {
                if entry.sdk_changed && !stop.0.load(Ordering::Acquire) {
                    bar = bar.child(
                        Button::new("restart-sdk-build", lang.translate("Restart with new SDK"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(entry) = this
                                    .history
                                    .iter_mut()
                                    .find(|entry| entry.id == id && entry.sdk_changed)
                                    && let Some(stop) = &entry.stop
                                {
                                    entry.restart = true;
                                    stop.0.store(true, Ordering::Release);
                                    cx.notify();
                                }
                            })),
                    );
                }
                let flag = stop.0.clone();
                bar = bar.child(
                    Button::new("stop-build", lang.translate("Stop"))
                        .color(Color::Error)
                        .on_click(move |_, _, _| flag.store(true, Ordering::Release)),
                );
            } else if entry.spec.mode != Mode::Sync {
                let system = entry.spec.system;
                let mode = entry.spec.mode;
                let module = entry.spec.module.clone();
                let previous = entry.spec.failed.clone();
                bar = bar.child(
                    Button::new("repeat-build", lang.translate("Rerun"))
                        .start_icon(Icon::new(IconName::RotateCcw).size(IconSize::Small))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start(
                                mode,
                                Some((tree, system, previous.clone(), module.clone())),
                                cx,
                            )
                        })),
                );
                if entry.status == "Failed"
                    && entry.failure.is_some()
                    && workspace::ferron::hub_enabled(cx)
                    && sdk::trusted(self.project.read(cx), cx)
                {
                    bar = bar.child(
                        Button::new(
                            "hub-failure",
                            if matches!(lang, UiLanguage::Russian) {
                                "Поручить Agent Hub"
                            } else {
                                "Send to Agent Hub"
                            },
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if !sdk::trusted(this.project.read(cx), cx) {
                                    return;
                                }
                                if let Some(entry) =
                                    this.history.iter().find(|entry| entry.id == id)
                                    && let Some((command, exit_code)) = &entry.failure
                                {
                                    let module = if entry.spec.module.is_empty() {
                                        "."
                                    } else {
                                        &entry.spec.module
                                    };
                                    let mut lines = Vec::new();
                                    let mut remaining = 8192usize.saturating_sub(module.len() + 16);
                                    for line in entry.output.iter().rev() {
                                        let cleaned = hub_relative(line, &entry.spec.root);
                                        let Some(left) = remaining.checked_sub(cleaned.len() + 1)
                                        else {
                                            break;
                                        };
                                        remaining = left;
                                        lines.push(cleaned);
                                    }
                                    lines.reverse();
                                    let mut problems = Vec::new();
                                    entry.collect_problems(&mut problems);
                                    problems.retain(|problem| {
                                        problem.target.is_some() && !problem.warning
                                    });
                                    let problems = problems
                                        .into_iter()
                                        .map(|problem| {
                                            let cleaned =
                                                hub_relative(&problem.message, &entry.spec.root);
                                            (problem, cleaned)
                                        })
                                        .collect();
                                    let request = workspace::ferron::HubSources::Failure {
                                        problems,
                                        entry: id,
                                        tree,
                                        root: entry.spec.root.clone(),
                                        system: entry.spec.system.program().into(),
                                        module: if entry.spec.module.is_empty() {
                                            ".".into()
                                        } else {
                                            entry.spec.module.clone()
                                        },
                                        tests: entry
                                            .failed
                                            .iter()
                                            .enumerate()
                                            .map(|(index, test)| (index, hub_line(test)))
                                            .collect(),
                                        command: hub_relative(command, &entry.spec.root),
                                        exit_code: *exit_code,
                                        output: format!("Module: {module}\n{}", lines.join("\n")),
                                        truncated: entry.truncated
                                            || lines.len() != entry.output.len(),
                                    };
                                    window.dispatch_action(Box::new(request), cx);
                                }
                            },
                        )),
                    );
                }
                if !entry.failed.is_empty() {
                    let module = entry.spec.module.clone();
                    let failed = entry.failed.clone();
                    bar = bar.child(
                        Button::new("failed-tests", lang.translate("Run failed tests")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.start(
                                    Mode::Test,
                                    Some((tree, system, failed.clone(), module.clone())),
                                    cx,
                                )
                            }),
                        ),
                    );
                }
            }
            let count = entry.output.len();
            let list = gpui::uniform_list(
                ("build-lines", id),
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let Some(entry) = this.history.iter().find(|entry| entry.id == id) else {
                        return vec![];
                    };
                    range
                        .filter_map(|index| {
                            let text = entry.output.get(index)?;
                            let line = lang.translate(text).to_owned();
                            let dependency = entry.paths.get(index).cloned().flatten();
                            let color = if text.contains("error")
                                || text.contains("FAILED")
                                || text.ends_with('✗')
                            {
                                Color::Error
                            } else if text.contains("warning") {
                                Color::Warning
                            } else if text.ends_with("ok") || text.ends_with('✓') {
                                Color::Success
                            } else {
                                Color::Default
                            };
                            let location =
                                model::location(text, &entry.spec.root).map(|mut location| {
                                    if !entry.spec.module.is_empty() {
                                        location.file =
                                            format!("{}/{}", entry.spec.module, location.file);
                                    }
                                    location
                                });
                            Some(
                                h_flex()
                                    .id(("line", index))
                                    .px_2()
                                    .h(px(23.))
                                    .gap_2()
                                    .child(Label::new(line).color(color).single_line())
                                    .when_some(dependency, |row, path| {
                                        row.cursor_pointer().on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                if let Some(entry) = this
                                                    .history
                                                    .iter_mut()
                                                    .find(|entry| entry.id == id)
                                                {
                                                    entry.selected_path = Some(path.clone());
                                                    cx.notify();
                                                }
                                            },
                                        ))
                                    })
                                    .when_some(location, |row, location| {
                                        row.cursor_pointer().on_click(cx.listener(
                                            move |this, _, window, cx| {
                                                this.jump(tree, location.clone(), window, cx)
                                            },
                                        ))
                                    }),
                            )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1();
            body = body
                .child(
                    h_flex()
                        .px_2()
                        .gap_2()
                        .h(px(28.))
                        .child(
                            Label::new(lang.translate(if entry.coverage.stale {
                                "Stale report"
                            } else {
                                entry.status
                            }))
                            .color(if entry.coverage.stale {
                                Color::Warning
                            } else {
                                color
                            }),
                        )
                        .child(
                            Label::new(if let Some(path) = &entry.selected_path {
                                format!("{name} → {path}")
                            } else {
                                entry.spec.root.display().to_string()
                            })
                            .color(Color::Muted)
                            .truncate(),
                        ),
                )
                .child(list);
        }
        v_flex()
            .track_focus(&self.focus)
            .size_full()
            .child(bar)
            .when(!self.error.is_empty(), |view| {
                view.child(Label::new(lang.translate(&self.error).to_string()).color(Color::Error))
            })
            .child(h_flex().flex_1().min_h_0().child(history).child(body))
    }
}

pub(super) fn redact(line: &str) -> String {
    static PRIVATE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)(?:https?://[^/\s]+@|authorization\s*:|(?:_auth(?:token)?|token|password|api[_-]?key)\s*[:=]|bearer\s+\S+)").expect("credential pattern")
    });
    if PRIVATE.is_match(line) {
        "[••••]".to_owned()
    } else {
        line.to_owned()
    }
}
#[test]
fn hides_registry_credentials() {
    for line in [
        "//example.org/:_authToken=secret",
        "https://user:secret@example.org",
        "Authorization: Bearer secret",
    ] {
        assert!(!redact(line).contains("secret"));
    }
    assert_eq!(redact("src/main.rs:8:9"), "src/main.rs:8:9");
}

impl Builds {
    fn publish_problems(
        &self,
        completed: Option<(WorktreeId, workspace::ferron::BuildOrigin)>,
        cx: &mut Context<Self>,
    ) {
        let mut scopes = Vec::new();
        let mut problems = Vec::new();
        for entry in &self.history {
            if entry.stop.is_some()
                || entry.status == "Stopped"
                || !matches!(entry.spec.mode, Mode::Test | Mode::Build | Mode::Coverage)
            {
                continue;
            }
            let scope = (
                entry.tree,
                &entry.spec.module,
                entry.spec.system,
                entry.spec.mode,
            );
            if scopes.contains(&scope) {
                continue;
            }
            scopes.push(scope);
            entry.collect_problems(&mut problems);
        }
        let owner = self.owner.clone();
        cx.defer(move |cx| {
            if let Some(owner) = owner.upgrade() {
                owner.update(cx, |owner, cx| {
                    owner.publish_build_problems(BuildProblems(problems, completed), cx)
                });
            }
        });
    }
}

impl Entry {
    fn new(id: usize, tree: WorktreeId, spec: Spec) -> Self {
        Self {
            id,
            tree,
            spec,
            started: Instant::now(),
            elapsed: 0.,
            status: "Running",
            stop: None,
            sdk_changed: false,
            restart: false,
            pending_trees: VecDeque::new(),
            output: VecDeque::new(),
            truncated: false,
            failure: None,
            stages: vec![],
            tests: Default::default(),
            failed: vec![],
            coverage: Default::default(),
            details: Default::default(),
            dependency_path: vec![],
            paths: VecDeque::new(),
            selected_path: None,
        }
    }
    fn build_origin(&self) -> workspace::ferron::BuildOrigin {
        workspace::ferron::BuildOrigin {
            module: self.spec.module.clone(),
            system: self.spec.system.program().to_owned(),
            mode: self.spec.mode.title().to_string(),
        }
    }

    fn collect_problems(&self, problems: &mut Vec<Problem>) {
        let target = |location: &model::Location| {
            let path = self.relative(&location.file);
            let path = RelPath::from_unix_str(&path).ok()?.into_arc();
            Some(((self.tree, path).into(), location.row, location.column))
        };
        let start = problems.len();
        for (suite, tests) in &self.tests {
            for (case, failed) in tests {
                if *failed {
                    let message = format!("{suite}#{case}");
                    let target = self
                        .details
                        .get(&message)
                        .and_then(|(_, location)| location.as_ref())
                        .and_then(target);
                    problems.push(Problem {
                        build: Some(self.build_origin()),
                        diagnostic: None,
                        source: "Tests",
                        message,
                        warning: false,
                        target,
                    });
                }
            }
        }
        let mut previous = "";
        for line in &self.output {
            let text = line.trim();
            let message = if text.starts_with("-->") {
                previous
            } else {
                text
            };
            previous = text;
            let warning = message.contains("warning")
                || message.starts_with("w:")
                || message.starts_with("[WARNING]");
            if !(warning
                || message.contains("error")
                || message.starts_with("[ERROR]")
                || message.starts_with("e:")
                || (self.status == "Failed" && self.spec.system == System::Go))
            {
                continue;
            }
            if let Some(location) = model::location(text, &self.spec.root) {
                let message = if self.spec.system == System::Cargo && !text.starts_with("-->") {
                    message
                        .split_once(": ")
                        .map_or(message, |(_, description)| description)
                } else {
                    message
                };
                problems.push(Problem {
                    build: Some(self.build_origin()),
                    diagnostic: None,
                    source: "Build",
                    message: message.to_owned(),
                    warning,
                    target: target(&location),
                });
            }
        }
        if self.status == "Failed" && problems.iter().skip(start).all(|problem| problem.warning) {
            problems.push(Problem {
                build: Some(self.build_origin()),
                diagnostic: None,
                source: if self.spec.mode == Mode::Test {
                    "Tests"
                } else {
                    "Build"
                },
                message: format!(
                    "{} · {}",
                    self.spec.system.program(),
                    self.output
                        .back()
                        .map(String::as_str)
                        .unwrap_or(self.status)
                ),
                warning: false,
                target: None,
            });
        }
    }
}

#[test]
fn build_problems_preserve_module_and_panic_location() {
    let mut entry = Entry::new(
        1,
        WorktreeId::from_usize(1),
        Spec {
            root: "app".into(),
            module: "app".into(),
            system: System::Cargo,
            mode: Mode::Test,
            failed: vec![],
            selected: None,
        },
    );
    for line in [
        "test math::sum ... FAILED",
        "thread 'math::sum' panicked at src/lib.rs:5:9:",
        "src/main.rs:3:4: warning: unused import",
        "../outside.rs:1:1: error: bad path",
    ] {
        entry.update(Message::Line(line.into()));
    }
    let mut rows = Vec::new();
    entry.collect_problems(&mut rows);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| {
        row.source == "Tests"
            && row.target.as_ref().is_some_and(|(path, line, column)| {
                path.path.as_unix_str() == "app/src/lib.rs" && (*line, *column) == (4, 8)
            })
    }));
    assert!(rows.iter().any(|row| row.source == "Build"
        && row.warning
        && row.message == "warning: unused import"));
}

fn hub_relative(line: &str, root: &std::path::Path) -> String {
    if let Some(root) = root.to_str().filter(|root| root.len() > 1) {
        let relative = line.replace(&format!("{root}/"), "");
        return hub_line(&workspace::ferron::clean_hub_message(&relative));
    }
    hub_line(&workspace::ferron::clean_hub_message(line))
}

fn hub_line(line: &str) -> String {
    let line = redact(line);
    if line.chars().any(char::is_control)
        || line.contains(['\\', '~'])
        || line.contains("://")
        || workspace::ferron::private_hub_path(&line)
        || [
            "secret",
            "private key",
            "password",
            "token",
            "credential",
            "bearer",
            "api_key",
            "api-key",
            "ghp_",
            "sk-",
            "authorization",
        ]
        .iter()
        .any(|key| line.to_ascii_lowercase().contains(key))
    {
        return "[••••]".to_string();
    }
    line
}

#[test]
fn filters_private_build_lines_before_drafting() {
    for line in [
        "fatal error: /opt/example/Team Green/private.h: No such file or directory",
        "extern location for library does not exist: /opt/example/Team Green/liblibrary.rlib",
        "--extern library=/opt/example/Team Green/liblibrary.rlib",
    ] {
        let cleaned = hub_relative(line, std::path::Path::new("/repo"));
        assert!(cleaned.ends_with("[••••]"));
        assert!(!cleaned.contains("Green"));
        assert!(cleaned.starts_with(line.split_whitespace().next().expect("message")));
    }
    assert_eq!(
        workspace::ferron::clean_hub_message(
            "src/main.rs: error /opt/Team Green/private.h\nsee src/lib.rs:3"
        ),
        "src/main.rs: error [••••]\nsee src/lib.rs:3"
    );
    for quote in ['`', '"', '\''] {
        let message = format!(
            "src/lib.rs:3: couldn't read {quote}/opt/example/Team Green/private.h{quote} missing"
        );
        assert_eq!(
            hub_relative(&message, std::path::Path::new("/repo")),
            "src/lib.rs:3: couldn't read [••••] missing"
        );
        let relative = format!("see {quote}src/Team Green/public.h{quote}");
        assert_eq!(
            hub_relative(&relative, std::path::Path::new("/repo")),
            relative
        );
    }
    for message in [
        "could not read `/opt/example/missing.rs`",
        "missing header /opt/example/problem.h",
        "src/lib.rs:3: missing '/opt/example/file'",
    ] {
        let cleaned = hub_relative(message, std::path::Path::new("/repo"));
        assert!(!cleaned.contains("/opt/"));
        assert!(cleaned.contains("missing") || cleaned.contains("could not read"));
    }
    assert_eq!(hub_line("clang -I/home/example/sdk/include"), "[••••]");
    assert_eq!(hub_line("included from </opt/example/tool.h>"), "[••••]");
    assert_eq!(
        hub_line("clang -Isrc/include src/module.c"),
        "clang -Isrc/include src/module.c"
    );
    for line in [
        "clang -o/tmp/example/product.o",
        "clang -include/opt/example/prefix.h",
        "rustc @/home/example/build.rsp",
        "ld -Wl,-rpath,/opt/example/lib",
        "clang -idirafter/etc/build",
        "at /home/test/file",
        "C:\\users\\test",
        "\x1b[32mprivate",
        "token=bad",
        "cat ../other/source",
        "cat src/.env",
        "cmd --file=/etc/example",
        "https://example.test/a",
        "secret: private",
    ] {
        assert_eq!(hub_line(line), "[••••]");
    }
    assert_eq!(
        hub_relative("/project/src/lib.rs:3:7", std::path::Path::new("/project")),
        "src/lib.rs:3:7"
    );
    assert_eq!(
        hub_line("cargo test --manifest-path sub/Cargo.toml"),
        "cargo test --manifest-path sub/Cargo.toml"
    );
    assert_eq!(hub_line("cargo test"), "cargo test");
}

fn on_task_branch(checkout: &std::path::Path, branch: &str) -> bool {
    let git = checkout.join(".git");
    let metadata = if git.is_dir() {
        git
    } else {
        let Ok(reference) = std::fs::read_to_string(git) else {
            return false;
        };
        let Some(path) = reference.trim().strip_prefix("gitdir: ") else {
            return false;
        };
        checkout.join(path)
    };
    std::fs::read_to_string(metadata.join("HEAD"))
        .is_ok_and(|head| head.trim_end() == format!("ref: refs/heads/{branch}"))
}

#[cfg(test)]
#[gpui::test]
async fn repeat_gate_observes_revoked_worktree_trust(cx: &mut gpui::TestAppContext) {
    use project::trusted_worktrees::{PathTrust, TrustedWorktrees};
    use util::path;

    crate::tests::init_test(cx);
    cx.update(|cx| project::trusted_worktrees::init(Default::default(), cx));
    let fs = project::FakeFs::new(cx.executor());
    fs.insert_tree(path!("/repo"), serde_json::json!({"module": {}}))
        .await;
    let project = project::Project::test(fs, [path!("/repo").as_ref()], cx).await;
    let (store, tree) = project.read_with(cx, |project, cx| {
        let tree = project.worktrees(cx).next().expect("test tree");
        (project.worktree_store(), tree.read(cx).id())
    });
    let permissions = cx.update(|cx| TrustedWorktrees::try_get_global(cx).expect("trust store"));
    permissions.update(cx, |permissions, cx| {
        permissions.trust(
            &store,
            [PathTrust::Worktree(tree)].into_iter().collect(),
            cx,
        );
    });
    assert!(project.read_with(cx, sdk::trusted));
    permissions.update(cx, |permissions, cx| {
        permissions.restrict(
            store.downgrade(),
            [PathTrust::Worktree(tree)].into_iter().collect(),
            cx,
        );
    });
    assert!(!project.read_with(cx, sdk::trusted));
}

#[cfg(test)]
mod dependency_tests {
    use super::*;

    async fn cargo_report(root: &std::path::Path, id: usize, mode: Mode, module: &str) -> Entry {
        let mut entry = finished(id, mode, module, "Running");
        entry.spec.root = root.join(module);
        entry.paths.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, mut receiver) = futures::channel::mpsc::channel(16);
        let spec = entry.spec.clone();
        let work = async move {
            let executor = gpui::BackgroundExecutor::new(Arc::new(gpui::ThreadedDispatcher::new()));
            if mode == Mode::Sync {
                let step = Step {
                    program: "cargo".into(),
                    args: vec!["fetch".into(), "--offline".into()],
                    env: Default::default(),
                    cwd: Default::default(),
                };
                runner::execute(&executor, root, step, sender, stop, None).await
            } else {
                runner::run(&executor, spec, sender, stop).await
            }
        };
        let collect = async {
            while let Some(message) = receiver.next().await {
                entry.update(message);
            }
        };
        let (result, ()) = futures::join!(work, collect);
        entry.update(Message::Done(result));
        entry
    }

    #[test]
    fn cargo_sync_refreshes_nested_transitive_versions() -> Result<()> {
        use std::fs;
        let root = std::env::temp_dir().join(format!("ferron-tree-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = smol::block_on(async {
            let manifest = |name: &str, version: &str, dependency: &str| {
                fs::write(
                    root.join(name).join("Cargo.toml"),
                    format!(
                        "[package]\nname='{name}'\nversion='{version}'\nedition='2021'\n[dependencies]\n{dependency}\n"
                    ),
                )
            };
            for module in ["app", "middle", "leaf"] {
                fs::create_dir_all(root.join(module).join("src"))?;
                fs::write(root.join(module).join("src/lib.rs"), "")?;
            }
            fs::write(
                root.join("Cargo.toml"),
                "[workspace]\nmembers=['app','middle','leaf']\nresolver='2'\n",
            )?;
            manifest("app", "1.0.0", "middle={path='../middle'}")?;
            manifest("middle", "1.0.0", "leaf={path='../leaf'}")?;
            let mut history = Vec::new();
            for (id, version) in [(1, "1.0.0"), (4, "2.0.0")] {
                manifest("leaf", version, "")?;
                let sync = cargo_report(&root, id, Mode::Sync, "").await;
                ensure!(sync.status == "Succeeded", "{:?}", sync.output);
                history.insert(0, sync);
                let mut modules = pending_after_build(&mut history, id, &root);
                if id == 1 {
                    assert!(modules.is_empty());
                    modules.extend([String::new(), "app".into()]);
                } else {
                    assert_eq!(modules, ["", "app"]);
                    assert!(reports_for(&history).values().all(|report| report.stale));
                }
                while let Some(module) = modules.pop_front() {
                    let next = history.len() + 1;
                    let mut entry = cargo_report(&root, next, Mode::Tree, &module).await;
                    entry.pending_trees = modules;
                    ensure!(entry.status == "Succeeded", "{:?}", entry.output);
                    history.insert(0, entry);
                    modules = pending_after_build(&mut history, next, &root);
                }
                let reports = reports_for(&history);
                assert_eq!(reports.len(), 2);
                for module in ["", "app"] {
                    let report = reports
                        .get(&(root.join(module), "Cargo.toml"))
                        .context("missing tree")?;
                    assert!(!report.stale);
                    assert!(
                        report
                            .paths
                            .iter()
                            .any(|path| path.contains("middle v1.0.0")
                                && path.contains(&format!("leaf v{version}"))),
                        "{:?}",
                        report.paths
                    );
                }
            }
            Ok(())
        });
        fs::remove_dir_all(root)?;
        result
    }

    fn finished(id: usize, mode: Mode, module: &str, status: &'static str) -> Entry {
        let mut entry = Entry::new(
            id,
            WorktreeId::from_usize(1),
            Spec {
                module: module.to_owned(),
                root: std::path::Path::new("root").join(module),
                system: System::Cargo,
                mode,
                failed: vec![],
                selected: None,
            },
        );
        entry.status = status;
        entry.paths.push_back(Some(Arc::from("demo → example")));
        entry
    }

    #[test]
    fn tree_failure_continues_but_stop_or_changed_root_cancels() {
        let root = std::path::Path::new("root");
        for (status, directory, continues) in [
            ("Stopped", root, false),
            ("Failed", root, true),
            ("Succeeded", std::path::Path::new("different"), false),
        ] {
            let mut entry = finished(2, Mode::Tree, "lib", status);
            entry.pending_trees.push_back("app".into());
            let mut history = [entry];
            let modules = pending_after_build(&mut history, 2, directory);
            assert_eq!(modules.len(), usize::from(continues));
            assert!(pending_after_build(&mut history, 2, directory).is_empty());
        }
    }

    #[test]
    fn refresh_requires_a_matching_previous_tree() {
        let mut sync = finished(3, Mode::Sync, "", "Succeeded");
        let mut tree = finished(1, Mode::Tree, "", "Succeeded");
        assert!(refresh_after_sync(&sync, &[]).is_empty());
        assert_eq!(refresh_after_sync(&sync, std::slice::from_ref(&tree)), [""]);
        sync.status = "Failed";
        assert!(refresh_after_sync(&sync, std::slice::from_ref(&tree)).is_empty());
        sync.status = "Succeeded";
        tree.tree = WorktreeId::from_usize(2);
        let mut other = finished(2, Mode::Tree, "other", "Succeeded");
        other.spec.system = System::Gradle;
        let history = [
            tree,
            other,
            finished(4, Mode::Tree, "later", "Succeeded"),
            finished(1, Mode::Tree, "failed", "Failed"),
            finished(1, Mode::Tree, "lib", "Succeeded"),
            finished(2, Mode::Tree, "lib", "Succeeded"),
        ];
        assert_eq!(refresh_after_sync(&sync, &history), ["lib"]);
    }

    #[test]
    fn nested_report_keeps_its_path_and_recovers_after_failure() -> Result<()> {
        let key = (std::path::Path::new("root").join("lib"), "Cargo.toml");
        let mut history = vec![finished(1, Mode::Tree, "lib", "Succeeded")];
        assert!(
            !reports_for(&history)
                .get(&key)
                .context("missing module")?
                .stale
        );
        history.insert(0, finished(2, Mode::Sync, "", "Failed"));
        let reports = reports_for(&history);
        let report = reports.get(&key).context("lost previous report")?;
        assert!(report.stale);
        assert_eq!(report.paths.len(), 1);
        history.insert(0, finished(3, Mode::Tree, "lib", "Succeeded"));
        assert!(
            !reports_for(&history)
                .get(&key)
                .context("missing new report")?
                .stale
        );
        Ok(())
    }
}
