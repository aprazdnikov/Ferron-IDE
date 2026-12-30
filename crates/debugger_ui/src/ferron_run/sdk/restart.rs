use super::super::{Key, templates};
use super::*;
use futures::{FutureExt as _, channel::oneshot, future::Shared};
use gpui::{Global, WeakEntity};
use terminal::{TaskStatus, Terminal};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use workspace::notifications::NotifyTaskExt;

#[derive(Clone)]
pub(in crate::ferron_run) enum Process {
    Task(task::TaskId, Shared<oneshot::Receiver<()>>),
    Debug(WeakEntity<project::debugger::session::Session>),
}

#[derive(Clone)]
pub(in crate::ferron_run) struct Run {
    workspace: WeakEntity<Workspace>,
    key: Key,
    tree: project::WorktreeId,
    root: PathBuf,
    directory: PathBuf,
    kind: Kind,
    sdk: Option<PathBuf>,
    process: Option<Process>,
    restarting: std::rc::Rc<std::cell::Cell<bool>>,
}

#[derive(Default)]
pub(in crate::ferron_run) struct Runs(Vec<Run>);
impl Global for Runs {}

fn scope(launch: &Launch) -> Option<(Kind, Option<&str>)> {
    match launch {
        Launch::Run(task) => {
            if task.env.contains_key("PATH") {
                return None;
            }
            let kind = if task.command == templates::PYTHON {
                Kind::Python
            } else {
                command_kind(&task.command)?
            };
            Some((kind, task.cwd.as_deref()))
        }
        Launch::Debug(scenario) => {
            let config = &scenario.config;
            if config.get("request").and_then(|v| v.as_str()) == Some("attach") {
                return None;
            }
            let cwd = config.get("cwd").and_then(|v| v.as_str());
            let kind = match scenario.adapter.as_ref() {
                "JavaScript" if config.get("runtimeExecutable").is_none() => Kind::Node,
                "Java" if config.get("javaExec").is_none() => Kind::Java,
                "Delve" => Kind::Go,
                "Debugpy"
                    if config.get("python").and_then(|v| v.as_str()) == Some(templates::PYTHON) =>
                {
                    Kind::Python
                }
                _ => {
                    let task::BuildTaskDefinition::Template { task_template, .. } =
                        scenario.build.as_ref()?
                    else {
                        return None;
                    };
                    return Some((
                        command_kind(&task_template.command)?,
                        task_template.cwd.as_deref().or(cwd),
                    ));
                }
            };
            Some((kind, cwd))
        }
    }
}

pub(in crate::ferron_run) fn track(
    key: &Key,
    launch: &Launch,
    tree: &project::Worktree,
    workspace: &Workspace,
    cx: &Context<Workspace>,
) -> Option<Run> {
    let (kind, cwd) = scope(launch)?;
    let root = tree.abs_path();
    let directory = working_directory(&root, cwd);
    let sdk = effective(
        workspace.project().read(cx),
        tree.id(),
        kind,
        &directory,
        cx,
    )
    .log_err()?;
    Some(Run {
        tree: tree.id(),
        workspace: cx.weak_entity(),
        key: key.clone(),
        root: root.to_path_buf(),
        directory,
        kind,
        sdk,
        process: None,
        restarting: Default::default(),
    })
}

impl Run {
    pub(in crate::ferron_run) fn remember(mut self, process: Process, cx: &mut App) {
        self.process = Some(process);
        let runs = &mut cx.global_mut::<Runs>().0;
        runs.retain(|run| {
            run.workspace.upgrade().is_some()
                && match &run.process {
                    Some(Process::Task(_, done)) => done.clone().now_or_never().is_none(),
                    Some(Process::Debug(session)) => session.upgrade().is_some(),
                    None => false,
                }
        });
        runs.push(self);
    }

    fn terminal(&self, workspace: &Workspace, cx: &App) -> Option<Entity<Terminal>> {
        let Some(Process::Task(id, done)) = &self.process else {
            return None;
        };
        if done.clone().now_or_never().is_some() {
            return None;
        }
        let run_panel = terminal_view::terminal_panel::ferron_run_panel(workspace, cx);
        let run_panes = run_panel
            .as_ref()
            .map(|panel| panel.read(cx).panes())
            .unwrap_or_default();
        let panel = workspace.panel::<TerminalPanel>(cx);
        let panes = panel
            .as_ref()
            .map(|panel| panel.read(cx).panes())
            .unwrap_or_default();
        workspace
            .panes()
            .iter()
            .chain(panes)
            .chain(run_panes)
            .flat_map(|pane| pane.read(cx).items())
            .filter_map(|item| item.act_as::<TerminalView>(cx))
            .map(|view| view.read(cx).terminal().clone())
            .find(|terminal| {
                terminal.read(cx).task().is_some_and(|task| {
                    task.status == TaskStatus::Running
                        && task.spawned_task.id == *id
                        && task
                            .spawned_task
                            .cwd
                            .as_ref()
                            .is_some_and(|cwd| cwd == &self.directory)
                })
            })
    }

    fn session(
        &self,
        workspace: &Workspace,
        cx: &App,
    ) -> Option<Entity<project::debugger::session::Session>> {
        let Some(Process::Debug(id)) = &self.process else {
            return None;
        };
        workspace
            .project()
            .read(cx)
            .dap_store()
            .read(cx)
            .sessions()
            .find(|session| {
                session.entity_id() == id.entity_id() && !session.read(cx).is_terminated()
            })
            .cloned()
    }

    fn live(&self, workspace: &Workspace, cx: &App) -> bool {
        self.session(workspace, cx).is_some() || self.terminal(workspace, cx).is_some()
    }

    fn restart(&self, window: &mut Window, cx: &mut App) {
        let Some(owner) = self.workspace.upgrade() else {
            return;
        };
        if self.restarting.replace(true) {
            return;
        }
        let run = self.clone();
        let contexts = owner.update(cx, |workspace, cx| {
            tasks_ui::task_contexts(workspace, window, cx)
        });
        window
            .spawn(cx, async move |cx| {
                let _reset = util::defer({
                    let restarting = run.restarting.clone();
                    move || restarting.set(false)
                });
                let contexts = contexts.await;
                let stop = owner.update(cx, |workspace, cx| -> Result<_> {
                    let (config, current) =
                        super::super::prepare_configuration(&run.key, &contexts, workspace, cx)?;
                    ensure!(
                        current.is_some_and(|next| next.tree == run.tree
                            && next.kind == run.kind
                            && next.directory == run.directory
                            && next.sdk != run.sdk),
                        "Configuration changed"
                    );
                    ensure!(
                        active_tree(workspace, cx).is_some_and(|tree| tree
                            .read(cx)
                            .abs_path()
                            .as_ref()
                            == run.root),
                        "Project changed"
                    );
                    if let Some(session) = run.session(workspace, cx) {
                        let id = session.read(cx).session_id();
                        let store = workspace.project().read(cx).dap_store();
                        ensure!(
                            matches!(config.launch, Launch::Debug(_)),
                            "Configuration changed"
                        );
                        Ok(store.update(cx, |store, cx| store.shutdown_session(id, cx)))
                    } else {
                        let terminal = run.terminal(workspace, cx).context("Task finished")?;
                        let Launch::Run(task) = config.launch else {
                            anyhow::bail!("Configuration changed")
                        };
                        let next = contexts
                            .resolve_task(&config.source, &task)
                            .context("Task unavailable")?;
                        ensure!(
                            next.resolved.cwd.as_ref() == Some(&run.directory),
                            "Working directory changed"
                        );
                        Ok(terminal.update(cx, |terminal, cx| {
                            let Some(Process::Task(_, done)) = run.process.clone() else {
                                return gpui::Task::ready(Err(anyhow::anyhow!("Task finished")));
                            };
                            terminal.kill_active_task();
                            cx.background_spawn(async move {
                                done.await?;
                                Ok(())
                            })
                        }))
                    }
                })?;
                let timeout = cx.background_executor().timer(Duration::from_secs(30));
                match futures::future::select(stop, timeout).await {
                    futures::future::Either::Left((result, _)) => result?,
                    _ => anyhow::bail!("Timed out waiting for the previous process to stop"),
                }
                owner.update_in(cx, |workspace, window, cx| {
                    super::super::start_configuration(run.key, contexts, workspace, window, cx)
                })?
            })
            .detach_and_notify_err(self.workspace.clone(), window, cx);
    }
}

pub(in crate::ferron_run) fn buttons(
    owner: &WeakEntity<Workspace>,
    folder: &Path,
    kind: Option<Kind>,
    cx: &App,
) -> Vec<Button> {
    let Some(workspace) = owner.upgrade() else {
        return vec![];
    };
    let workspace = workspace.read(cx);
    if !trusted(workspace.project().read(cx), cx) {
        return vec![];
    }
    cx.global::<Runs>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, run)| {
            run.workspace == *owner
                && kind.is_none_or(|kind| kind == run.kind)
                && run.directory.starts_with(folder)
                && effective(
                    workspace.project().read(cx),
                    run.tree,
                    run.kind,
                    &run.directory,
                    cx,
                )
                .is_ok_and(|value| value != run.sdk)
                && run.live(workspace, cx)
        })
        .map(|(index, run)| {
            let run = run.clone();
            Button::new(
                ("restart-sdk", index),
                format!(
                    "{} · {} · {}",
                    UiLanguage::label(cx, "Restart with new SDK"),
                    run.kind.title(),
                    run.key.label
                ),
            )
            .on_click(move |_, window, cx| run.restart(window, cx))
        })
        .collect()
}

pub(in crate::ferron_run) fn effective(
    project: &Project,
    id: project::WorktreeId,
    kind: Kind,
    directory: &Path,
    cx: &App,
) -> Result<Option<PathBuf>> {
    let root = project
        .worktree_for_id(id, cx)
        .context("Project unavailable")?
        .read(cx)
        .abs_path();
    let relative = directory.strip_prefix(&root)?;
    if kind == Kind::Python {
        let path = ProjectPath {
            worktree_id: id,
            path: util::rel_path::RelPath::new(relative, util::paths::PathStyle::local())?
                .into_arc(),
        };
        return Ok(project
            .active_toolchain(path, "Python".into(), cx)
            .now_or_never()
            .context("Toolchain unavailable")?
            .map(|tool| PathBuf::from(tool.path.to_string())));
    }
    Ok(assignment(&root, directory, |folder| kind.read(folder, cx))?.map(|(_, path)| path))
}

pub(in crate::ferron_run) struct Snapshot {
    id: project::WorktreeId,
    buffers: Vec<(WeakEntity<language::Buffer>, Kind, PathBuf, Option<PathBuf>)>,
}

impl Snapshot {
    pub(in crate::ferron_run) fn capture(
        project: &Project,
        id: project::WorktreeId,
        includes: impl Fn(Kind, &util::rel_path::RelPath) -> bool,
        cx: &App,
    ) -> Self {
        let buffers = project
            .opened_buffers(cx)
            .into_iter()
            .filter_map(|buffer| {
                let path = buffer.read(cx).project_path(cx)?;
                if path.worktree_id != id {
                    return None;
                }
                let kind = KINDS.into_iter().find(|kind| {
                    kind.handles(path.path.as_unix_str()) && includes(*kind, &path.path)
                })?;
                let directory = project
                    .worktree_for_id(id, cx)?
                    .read(cx)
                    .absolutize(path.path.parent()?);
                let before = effective(project, id, kind, &directory, cx).log_err()?;
                Some((buffer.downgrade(), kind, directory, before))
            })
            .collect();
        Self { id, buffers }
    }

    pub(in crate::ferron_run) fn apply(
        self,
        project: &Entity<Project>,
        cx: &mut App,
    ) -> std::collections::BTreeSet<String> {
        let mut names = std::collections::BTreeSet::new();
        if !trusted(project.read(cx), cx) {
            return names;
        }
        let store = project.read(cx).lsp_store();
        let buffers = self
            .buffers
            .into_iter()
            .filter_map(|(buffer, kind, directory, before)| {
                let buffer = buffer.upgrade()?;
                let path = buffer.read(cx).project_path(cx)?;
                if path.worktree_id != self.id
                    || project
                        .read(cx)
                        .worktree_for_id(self.id, cx)?
                        .read(cx)
                        .absolutize(path.path.parent()?)
                        != directory
                    || effective(project.read(cx), self.id, kind, &directory, cx).log_err()?
                        == before
                {
                    return None;
                }
                if let Some(ids) = store
                    .read(cx)
                    .language_server_ids_for_opened_buffer(buffer.read(cx).remote_id())
                {
                    for id in ids {
                        if let Some(server) = store.read(cx).language_server_for_id(*id) {
                            names.insert(server.name().0.to_string());
                        }
                    }
                }
                Some(buffer)
            })
            .collect::<Vec<_>>();
        if !buffers.is_empty() {
            project.update(cx, |project, cx| {
                project.restart_language_servers_for_buffers(buffers, Default::default(), cx)
            });
        }
        names
    }
}
