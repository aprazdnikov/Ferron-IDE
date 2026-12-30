mod build;
mod editor;
mod formatting;
mod from_code;
mod modules;
mod new_project;
mod packages;
mod sdk;
mod structure;
mod templates;

use crate::debugger_panel::DebugPanel;
use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use dap::DapRegistry;
use db::kvp::KeyValueStore;
use gpui::{Action, Anchor, AnyView, Entity, WeakEntity};
use project::{TaskContexts, TaskSourceKind, trusted_worktrees::TrustedWorktrees};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use task::{DebugScenario, TaskTemplate};
use ui::{ContextMenu, IconButton, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    ferron::{RunControls, command},
    notifications::NotifyTaskExt,
};

pub(super) fn init(cx: &mut App) {
    sdk::init(cx);
    formatting::init(cx);
    from_code::init(cx);
    build::init(cx);
    new_project::init(cx);
    packages::init(cx);
    structure::init(cx);
    cx.set_global(RunControls(|workspace, cx| {
        let handle = workspace.weak_handle();
        AnyView::from(cx.new(|cx| Controls {
            _subscription: handle.upgrade().map(|entity| {
                cx.subscribe(&entity, |_, _, event, cx| {
                    if matches!(
                        event,
                        workspace::Event::ActiveItemChanged
                            | workspace::Event::WorktreeCreationChanged
                    ) {
                        cx.notify();
                    }
                })
            }),
            workspace: handle,
            storage: None,
            selected: None,
            recent: Vec::new(),
        }))
    }));
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
struct Key {
    debug: bool,
    label: String,
    root: Option<PathBuf>,
    source: PathBuf,
}

enum Launch {
    Run(TaskTemplate),
    Debug(DebugScenario),
}

struct Configuration {
    key: Key,
    source: TaskSourceKind,
    launch: Launch,
}

fn active_tree(workspace: &Workspace, cx: &App) -> Option<Entity<project::Worktree>> {
    let active = workspace
        .active_item(cx)
        .and_then(|item| item.project_path(cx))
        .map(|path| path.worktree_id);
    workspace
        .visible_worktrees(cx)
        .filter(|tree| {
            tree.read(cx)
                .root_entry()
                .is_some_and(|entry| entry.is_dir())
        })
        .min_by_key(|tree| Some(tree.read(cx).id()) != active)
}

fn storage_key(workspace: &Workspace, cx: &App) -> Option<String> {
    let root = active_tree(workspace, cx)?.read(cx).abs_path();
    let path = root.to_str()?;
    // Reopening a folder with a different set of files can allocate a new workspace ID.
    if workspace.project().read(cx).is_local() {
        Some(format!("ferron.run.local:{path}"))
    } else {
        Some(format!(
            "ferron.run.remote:{}:{path}",
            i64::from(workspace.database_id()?)
        ))
    }
}

fn configurations(workspace: &Workspace, cx: &App) -> Vec<Configuration> {
    let project = workspace.project().read(cx);
    let Some(inventory) = project.task_store().read(cx).task_inventory() else {
        return Vec::new();
    };
    let inventory = inventory.read(cx);
    let tree = active_tree(workspace, cx);
    let id = tree.as_ref().map(|tree| tree.read(cx).id());
    let tasks = id
        .into_iter()
        .flat_map(|id| inventory.worktree_templates_from_settings(id))
        .chain(inventory.global_templates_from_settings())
        .map(|(source, task)| (source, Launch::Run(task)));
    let scenarios = id
        .into_iter()
        .flat_map(|id| inventory.worktree_scenarios_from_settings(id))
        .chain(inventory.global_debug_scenarios_from_settings())
        .map(|(source, scenario)| (source, Launch::Debug(scenario)));
    tasks
        .chain(scenarios)
        .filter_map(|(source, launch)| {
            let (root, path) = match &source {
                TaskSourceKind::Worktree {
                    directory_in_worktree,
                    ..
                } => (
                    Some(tree.as_ref()?.read(cx).abs_path().to_path_buf()),
                    PathBuf::from(directory_in_worktree.as_unix_str()),
                ),
                TaskSourceKind::AbsPath { abs_path, .. } => (None, abs_path.clone()),
                _ => return None,
            };
            let (debug, label) = match &launch {
                Launch::Run(task) => (false, task.label.clone()),
                Launch::Debug(scenario) => (true, scenario.label.to_string()),
            };
            Some(Configuration {
                key: Key {
                    debug,
                    label,
                    root,
                    source: path,
                },
                source,
                launch,
            })
        })
        .collect()
}

struct Controls {
    _subscription: Option<gpui::Subscription>,
    workspace: WeakEntity<Workspace>,
    storage: Option<String>,
    selected: Option<Key>,
    recent: Vec<Key>,
}

impl Controls {
    fn select(&mut self, selected: Option<Key>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = &selected {
            self.recent.retain(|entry| entry != key);
            self.recent.insert(0, key.clone());
            self.recent.truncate(5);
        }
        self.selected = selected;
        cx.notify();
        if let Some(key) = self.storage.clone() {
            let store = KeyValueStore::global(cx);
            let value = serde_json::to_string(&self.selected);
            cx.background_spawn(async move { store.write_kvp(key, value?).await })
                .detach_and_notify_err(self.workspace.clone(), window, cx);
        }
    }

    fn menu(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<ContextMenu>> {
        let workspace = self.workspace.upgrade()?;
        let entries = configurations(workspace.read(cx), cx);
        let owner = cx.weak_entity();
        let selected = self.selected.clone();
        let recent = self.recent.clone();
        Some(ContextMenu::build(window, cx, move |mut menu, _, cx| {
            let mut occurrences = HashMap::default();
            for entry in &entries {
                *occurrences.entry(&entry.key).or_insert(0usize) += 1;
            }
            for debug in [false, true] {
                menu = menu.header(settings::UiLanguage::label(
                    cx,
                    if debug { "Debug" } else { "Run" },
                ));
                let mut empty = true;
                for config in entries.iter().filter(|config| config.key.debug == debug) {
                    empty = false;
                    let key = config.key.clone();
                    let duplicate = occurrences.get(&key).is_some_and(|count| *count > 1);
                    let mut label = key.label.clone();
                    if key.root.is_none() {
                        label.push_str(settings::UiLanguage::label(cx, " · Global"));
                    }
                    if duplicate {
                        label.push_str(settings::UiLanguage::label(cx, " · Duplicate name"));
                    }
                    let owner = owner.clone();
                    menu = menu.toggleable_entry_disabled_when(
                        label,
                        selected.as_ref() == Some(&key),
                        duplicate,
                        IconPosition::Start,
                        None,
                        move |window, cx| {
                            owner
                                .update(cx, |controls, cx| {
                                    controls.select(Some(key.clone()), window, cx)
                                })
                                .log_err();
                        },
                    );
                }
                if empty {
                    menu = menu.label(settings::UiLanguage::label(cx, "No saved configurations"));
                }
            }
            let edit = |debug| {
                let owner = owner.clone();
                move |window: &mut Window, cx: &mut App| {
                    owner
                        .update(cx, |controls, cx| editor::open(controls, debug, window, cx))
                        .log_err();
                }
            };
            let clear_owner = owner.clone();
            let run = edit(false);
            let debug = edit(true);
            let mut menu = menu
                .separator()
                .entry(
                    settings::UiLanguage::label(cx, "Clear selection"),
                    None,
                    move |window, cx| {
                        clear_owner
                            .update(cx, |controls, cx| controls.select(None, window, cx))
                            .log_err();
                    },
                )
                .entry(
                    settings::UiLanguage::label(cx, "Edit Run Configurations…"),
                    None,
                    run,
                )
                .entry(
                    settings::UiLanguage::label(cx, "Edit Debug Configurations…"),
                    None,
                    debug,
                )
                .separator()
                .action(
                    settings::UiLanguage::label(cx, "Edit tasks.json…"),
                    zed_actions::OpenProjectTasks.boxed_clone(),
                )
                .action(
                    settings::UiLanguage::label(cx, "Edit debug.json…"),
                    zed_actions::OpenProjectDebugTasks.boxed_clone(),
                );
            if let Ok(action) = cx.build_action("toolchain::Select", None) {
                menu = menu.separator().action(
                    settings::UiLanguage::label(cx, "Interpreter / SDK…"),
                    action,
                );
            }
            if let Ok(action) = cx.build_action("ferron::ManageSdks", None) {
                menu = menu.action(
                    settings::UiLanguage::label(cx, "Project SDKs and environments"),
                    action,
                );
            }
            let mut header = false;
            for key in recent
                .iter()
                .filter(|key| occurrences.get(*key) == Some(&1))
            {
                if !header {
                    menu = menu.header(settings::UiLanguage::label(cx, "Recently selected"));
                    header = true;
                }
                let key = key.clone();
                let owner = owner.clone();
                let kind = settings::UiLanguage::label(cx, if key.debug { "Debug" } else { "Run" });
                menu = menu.entry(
                    format!("{kind} · {}", key.label),
                    None,
                    move |window, cx| {
                        owner
                            .update(cx, |controls, cx| {
                                controls.select(Some(key.clone()), window, cx)
                            })
                            .log_err();
                    },
                );
            }
            menu
        }))
    }

    fn launch(&self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let contexts = workspace.update(cx, |workspace, cx| {
            tasks_ui::task_contexts(workspace, window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let contexts = contexts.await;
            workspace.update_in(cx, |workspace, window, cx| {
                start_configuration(key, contexts, workspace, window, cx)
            })?
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }
}

fn prepare_configuration(
    key: &Key,
    contexts: &TaskContexts,
    workspace: &Workspace,
    cx: &Context<Workspace>,
) -> Result<(Configuration, Option<sdk::restart::Run>)> {
    let mut run = None;
    ensure!(
        workspace.can_schedule_tasks(cx),
        settings::UiLanguage::label(cx, "Project is disconnected")
    );
    ensure!(
        !TrustedWorktrees::has_restricted_worktrees(
            &workspace.project().read(cx).worktree_store(),
            cx
        ),
        settings::UiLanguage::label(cx, "Run configurations require a trusted project")
    );
    let mut matches = configurations(workspace, cx)
        .into_iter()
        .filter(|entry| entry.key == *key);
    let mut config = matches.next().context(settings::UiLanguage::label(
        cx,
        "Configuration unavailable in this project. Select a configuration again.",
    ))?;
    ensure!(
        matches.next().is_none(),
        settings::UiLanguage::label(
            cx,
            "Duplicate configuration name. Rename one of the entries."
        )
    );
    if let TaskSourceKind::Worktree { id, .. } = &config.source {
        ensure!(
            Some(*id) == contexts.worktree(),
            settings::UiLanguage::label(
                cx,
                "The active project changed. Select a configuration again."
            )
        );
    }
    if workspace.project().read(cx).is_local()
        && let Some(tree) = active_tree(workspace, cx)
    {
        let project_path = contexts
            .task_context_for_worktree_id(tree.read(cx).id())
            .and_then(|context| context.project_env.get("PATH"))
            .map(String::as_str);
        run = sdk::restart::track(key, &config.launch, tree.read(cx), workspace, cx);
        sdk::configure(
            &mut config.launch,
            &tree.read(cx).abs_path(),
            project_path,
            cx,
        )?;
    }
    Ok((config, run))
}

fn start_configuration(
    key: Key,
    contexts: TaskContexts,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<()> {
    let (config, run) = prepare_configuration(&key, &contexts, workspace, cx)?;
    match config.launch {
        Launch::Run(task) => {
            let resolved = contexts.resolve_task(&config.source, &task).context(
                settings::UiLanguage::label(
                    cx,
                    "Open a file that provides the variables required by this task.",
                ),
            )?;
            if let Some(run) = run {
                use futures::FutureExt as _;
                let (finished, done) = futures::channel::oneshot::channel();
                run.remember(
                    sdk::restart::Process::Task(resolved.resolved.id.clone(), done.shared()),
                    cx,
                );
                workspace.schedule_resolved_task_with_completion(
                    config.source,
                    resolved,
                    false,
                    move |_, _| {
                        if finished.send(()).is_err() {
                            log::debug!("Run configuration released");
                        }
                    },
                    window,
                    cx,
                );
            } else {
                workspace.schedule_resolved_task(config.source, resolved, false, window, cx);
            }
        }
        Launch::Debug(scenario) => {
            ensure!(
                DapRegistry::global(cx).adapter(&scenario.adapter).is_some(),
                settings::UiLanguage::label(cx, "Debug adapter {adapter} is unavailable")
                    .replace("{adapter}", &scenario.adapter)
            );
            let panel = workspace
                .panel::<DebugPanel>(cx)
                .context(settings::UiLanguage::label(cx, "Debug panel unavailable"))?;
            let context = contexts
                .active_context()
                .cloned()
                .unwrap_or_default()
                .into();
            let store = workspace.project().read(cx).dap_store();
            let previous: Vec<_> = store
                .read(cx)
                .sessions()
                .map(|session| session.entity_id())
                .collect();
            panel.update(cx, |panel, cx| {
                panel.start_session(scenario, context, None, contexts.worktree(), window, cx)
            });
            let created = store
                .read(cx)
                .sessions()
                .find(|session| !previous.contains(&session.entity_id()))
                .map(|session| session.downgrade());
            if let (Some(run), Some(id)) = (run, created) {
                run.remember(sdk::restart::Process::Debug(id), cx);
            }
        }
    }
    Ok(())
}

impl Render for Controls {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let storage = self
            .workspace
            .upgrade()
            .and_then(|workspace| storage_key(workspace.read(cx), cx));
        if self.storage != storage {
            self.selected = storage
                .as_ref()
                .and_then(|key| KeyValueStore::global(cx).read_kvp(key).log_err().flatten())
                .and_then(|value| {
                    serde_json::from_str::<Option<Key>>(&value)
                        .log_err()
                        .flatten()
                });
            self.recent = self.selected.iter().cloned().collect();
            self.storage = storage;
        }
        let owner = cx.weak_entity();
        let label = self
            .selected
            .as_ref()
            .map(|key| {
                format!(
                    "{} · {}",
                    settings::UiLanguage::label(cx, if key.debug { "Debug" } else { "Run" }),
                    key.label
                )
            })
            .unwrap_or_else(|| settings::UiLanguage::label(cx, "Run / Debug").to_owned());
        let limit = if window.viewport_size().width < px(900.) {
            13
        } else {
            26
        };
        let title = if label.chars().count() > limit {
            format!("{}…", label.chars().take(limit - 1).collect::<String>())
        } else {
            label.clone()
        };
        let menu = PopoverMenu::new("ferron-configurations")
            .trigger_with_tooltip(
                Button::new("configuration", title)
                    .label_size(LabelSize::Small)
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
                Tooltip::text(label),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                owner
                    .update(cx, |controls, cx| controls.menu(window, cx))
                    .log_err()
                    .flatten()
            });
        let mut row = h_flex().gap_0p5().child(menu);
        for (debug, name, title, icon) in [
            (
                false,
                "task::Spawn",
                workspace::ferron::SPAWN_TASK,
                IconName::PlayFilled,
            ),
            (
                true,
                "debugger::Start",
                workspace::ferron::START_DEBUGGER,
                IconName::Debug,
            ),
        ] {
            if let Some(key) = self.selected.clone().filter(|key| key.debug == debug) {
                let title = settings::UiLanguage::label(cx, title);
                let description = format!("{title}: {}", key.label);
                row = row.child(
                    IconButton::new(name, icon)
                        .size(ButtonSize::Large)
                        .icon_color(Color::Success)
                        .aria_label(description.clone())
                        .tooltip(Tooltip::text(description))
                        .on_click(cx.listener(move |controls, _, window, cx| {
                            controls.launch(key.clone(), window, cx)
                        })),
                );
            } else {
                row = row.children(command(name, title, icon, Color::Success, cx));
            }
        }
        row
    }
}
