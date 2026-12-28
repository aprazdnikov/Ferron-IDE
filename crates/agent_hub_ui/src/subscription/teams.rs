use super::Subscription;
use crate::memory::field;
use agent_hub::client::teams::{Decision, Pending, Receipts, Response};
use agent_hub::client::{
    repositories::Repository,
    teams::{Draft, Scope, Session, State, WrongProject, allows, specialists, wire::*},
};
use editor::Editor;
use gpui::Entity;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use workspace::ferron::{HubIndicators, HubObservation, HubPaths};

const WRONG_PROJECT: &str =
    "Project mismatch. Verify the project and working copies before requesting a new preview.";

#[derive(Default)]
struct Form {
    items: BTreeMap<String, bool>,
    agent: bool,
    group: String,
    dispatch: String,
    steps: BTreeSet<usize>,
    target: String,
    pair: bool,
    routes: [(String, String); 2],
    stop: Option<Box<Plan>>,
    answers: Vec<(BTreeSet<usize>, Option<Entity<Editor>>)>,
    request: Option<serde_json::Value>,
}
#[derive(Clone)]
enum Edit {
    Mode(bool),
    Item(String, Option<bool>),
    Group(String),
    Dispatch(String),
    Step(usize),
    Target(String),
    Pair,
    Route(usize, String, bool),
    Stop(Option<Box<Plan>>),
    Back,
    Indicators,
    Choose(usize, usize, bool),
}
impl Form {
    fn edit(&mut self, edit: Edit) {
        match edit {
            Edit::Choose(index, option, multiple) => {
                if let Some((selected, _)) = self.answers.get_mut(index) {
                    if !selected.remove(&option) {
                        if !multiple {
                            selected.clear();
                        }
                        selected.insert(option);
                    }
                }
            }
            Edit::Mode(agent) => self.agent = agent,
            Edit::Item(id, read_only) => {
                if let Some(value) = read_only {
                    self.items.insert(id, value);
                } else {
                    self.items.remove(&id);
                }
            }
            Edit::Group(value) => {
                if self.group != value {
                    self.pair = false;
                    self.routes = Default::default();
                }
                self.group = value;
            }
            Edit::Dispatch(value) => self.dispatch = value,
            Edit::Target(value) => self.target = value,
            Edit::Step(index) => {
                if !self.steps.insert(index) {
                    self.steps.remove(&index);
                }
            }
            Edit::Pair => self.pair = !self.pair,
            Edit::Route(index, value, group) => {
                if let Some(route) = self.routes.get_mut(index) {
                    if group {
                        route.1 = value
                    } else {
                        route.0 = value
                    }
                }
            }
            Edit::Stop(value) => self.stop = value,
            Edit::Back | Edit::Indicators => {}
        }
    }
}

use settings::UiLanguage;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use ui::prelude::*;
use util::ResultExt;

pub(super) struct Tab {
    pub(super) session_id: uuid::Uuid,
    source: Entity<Subscription>,
    valid: Arc<AtomicBool>,
    receipts: Receipts,
    recovery: Option<uuid::Uuid>,
    session: Option<Session>,
    state: Option<State>,
    task: Option<String>,
    busy: bool,
    form: Form,
    fields: Option<[[Entity<Editor>; 3]; 2]>,
    preview: Option<(Draft, Preview)>,
    markers: bool,
    full_ids: bool,
    next_refresh: Instant,
    expiry: Option<gpui::Task<()>>,
    generation: u64,
    visible: bool,
    owner: gpui::EntityId,

    scopes: Vec<Scope>,
    error: Option<&'static str>,
    copies: Vec<(String, Repository)>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.valid.store(false, Ordering::Release);
    }
}
#[derive(Clone)]
enum Action {
    Details,
    Discover,
    Access(Scope),
    Edit(Edit),
    Preview(Box<Draft>),
    Confirm(String),
    Recover,
    Respond(Box<Pending>, Response),
    Stop(Box<Plan>),
    Poll,
    Select(String),
    Refresh,
    Office,
    Open(String, bool, Option<String>),
}
impl Tab {
    pub(super) fn new(
        source: Entity<Subscription>,
        session_id: uuid::Uuid,
        receipts: Receipts,
        cx: &mut Context<Self>,
    ) -> Self {
        let owner = source.read(cx).owner.entity_id();
        cx.on_release(move |_, cx| HubIndicators::replace(owner, None, cx))
            .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update(cx, |this, cx| {
                        if (this.visible || this.tree_needs_updates(cx))
                            && !this.busy
                            && this.current(cx)
                            && this.state.is_some()
                            && this.task.is_some()
                            && Instant::now() >= this.next_refresh
                        {
                            this.act(Action::Poll, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.observe(&source, |this, _, cx| {
            if !this.current(cx) {
                HubIndicators::replace(this.owner, None, cx);
                this.valid.store(false, Ordering::Release);
                this.session = None;
                this.state = None;
                this.copies.clear();
            }
            if let Ok(snapshot) = this.source.read(cx).current(cx)
                && this.generation != snapshot.generation
            {
                this.generation = snapshot.generation;
                this.next_refresh = Instant::now();
            }
            cx.notify();
        })
        .detach();
        let mut tab = Self {
            owner,
            visible: true,
            markers: true,
            full_ids: false,
            next_refresh: Instant::now(),
            expiry: None,
            generation: 0,
            preview: None,
            fields: None,
            form: Form::default(),
            scopes: Vec::new(),
            source,
            session_id,
            valid: Arc::new(AtomicBool::new(true)),
            receipts,
            recovery: None,
            session: None,
            state: None,
            task: None,
            busy: false,
            error: None,
            copies: Vec::new(),
        };
        tab.act(Action::Discover, cx);
        tab
    }
    fn current(&self, cx: &App) -> bool {
        let source = self.source.read(cx);
        self.valid.load(Ordering::Acquire)
            && source.current(cx).is_ok_and(|snapshot| {
                snapshot.session_id == self.session_id
                    && source.working_selection(cx).is_some_and(|selection| {
                        selection.canonical_root == Path::new(&snapshot.project.canonical_root)
                    })
            })
    }
    fn tree_needs_updates(&self, cx: &App) -> bool {
        self.markers
            && self
                .state
                .as_ref()
                .and_then(|state| state.attached.as_ref())
                .is_some_and(|catalog| {
                    catalog
                        .repositories
                        .iter()
                        .any(|repo| repo.worktree.is_some())
                })
            && self
                .source
                .read(cx)
                .owner
                .upgrade()
                .is_some_and(|workspace| {
                    workspace.read(cx).all_docks().iter().any(|dock| {
                        dock.read(cx)
                            .visible_panel()
                            .is_some_and(|panel| panel.panel_key() == "ProjectPanel")
                    })
                })
    }
    pub(super) fn visibility(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            self.next_refresh = Instant::now();
        }
    }
    fn publish(&mut self, cx: &mut Context<Self>) {
        self.expiry = None;
        let Some(state) = self
            .state
            .as_ref()
            .filter(|_| self.markers && self.current(cx))
        else {
            self.expiry = None;
            HubIndicators::replace(self.owner, None, cx);
            return;
        };
        let source = self.source.read(cx);
        let remote = source.project.read(cx).is_remote();
        let selection = source.working_selection(cx);
        let mut paths = HubPaths::default();
        for repo in state
            .attached
            .iter()
            .flat_map(|catalog| &catalog.repositories)
        {
            if remote {
                if !selection
                    .as_ref()
                    .zip(self.task.as_deref())
                    .is_some_and(|(selection, task)| {
                        state.ssh_copy_confirmed(&selection.canonical_root, task, repo)
                    })
                {
                    continue;
                }
            } else if !self.copies.iter().any(|(id, _)| id == &repo.repository_id) {
                continue;
            }
            paths.roots.push(repo.root.clone().into());
            let Some(copy) = repo.worktree.as_ref().filter(|copy| *copy != &repo.root) else {
                continue;
            };
            for change in &repo.changes {
                let Some(observed_ms) = HubIndicators::now_ms()
                    .and_then(|now| now.checked_sub(state.observation_age(change.observed_at.0)?))
                else {
                    continue;
                };
                let observation = HubObservation {
                    task: change.task_id.clone(),
                    repository: repo.repository_id.clone(),
                    worktree: copy.into(),
                    backend: change.backend.clone(),
                    observed_ms,
                };
                if change.source == "git"
                    && self.task.as_ref() == Some(&change.task_id)
                    && !change.path.chars().any(char::is_control)
                    && !change
                        .path
                        .split('/')
                        .any(|part| matches!(part, "" | "." | ".."))
                    && HubIndicators::now_ms()
                        .and_then(|now| observation.age(now))
                        .is_some()
                {
                    paths
                        .changes
                        .entry(Path::new(&repo.root).join(&change.path))
                        .or_default()
                        .push(observation);
                }
            }
        }
        if let Some(now) = HubIndicators::now_ms()
            && let Some(delay) = paths.next_expiry(now)
        {
            self.expiry = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
                this.update(cx, |this, cx| {
                    this.publish(cx);
                    cx.notify();
                })
                .log_err();
            }));
        }
        HubIndicators::replace(self.owner, Some(paths), cx);
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn visit_remote(
        &mut self,
        id: String,
        in_copy: bool,
        relative: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.current(cx) {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let Some(catalog) = state.attached.as_ref().or(state.catalog.as_ref()) else {
            return;
        };
        let Some(repository) = catalog
            .repositories
            .iter()
            .find(|repo| repo.repository_id == id)
            .cloned()
        else {
            return;
        };
        let Some(mut session) = self.session.take() else {
            return;
        };
        let task = self.task.clone();
        self.busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let (session, result) = cx
                .background_spawn(async move {
                    let paths = (|| {
                        let current = session.read(task.as_deref())?;
                        let fresh = current
                            .attached
                            .as_ref()
                            .or(current.catalog.as_ref())
                            .and_then(|list| {
                                list.repositories
                                    .iter()
                                    .find(|repo| repo.repository_id == id)
                            })
                            .ok_or_else(|| anyhow::anyhow!("Repository unavailable"))?;
                        anyhow::ensure!(
                            fresh.root == repository.root
                                && fresh.worktree == repository.worktree
                                && fresh.base_sha == repository.base_sha
                                && fresh.branch == repository.branch,
                            "SSH worktree changed"
                        );
                        let root = if in_copy {
                            fresh
                                .worktree
                                .as_deref()
                                .ok_or_else(|| anyhow::anyhow!("No worktree"))?
                        } else {
                            &fresh.root
                        };
                        let mut paths = vec![std::path::PathBuf::from(root)];
                        if let Some(path) = relative {
                            anyhow::ensure!(
                                !Path::new(&path).is_absolute()
                                    && fresh.changes.iter().any(|change| change.path == path),
                                "Changed SSH file"
                            );
                            paths.push(Path::new(root).join(path));
                        }
                        anyhow::Ok(paths)
                    })();
                    (session, paths)
                })
                .await;
            let opened = async {
                let opening = this.update_in(cx, |this, window, cx| {
                    anyhow::ensure!(this.current(cx), "Project changed");
                    this.session = Some(session);
                    Subscription::visit_remote(&this.source, result?, window, cx)
                })??;
                opening.await
            }
            .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.error = opened.err().map(|_| "Copy unavailable or replaced");
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.busy || !self.current(cx) {
            return;
        }
        if matches!(action, Action::Details) {
            self.full_ids = !self.full_ids;
            cx.notify();
            return;
        }
        if !matches!(action, Action::Confirm(_) | Action::Poll)
            && let Some(session) = self.session.as_mut()
        {
            session.discard_preview();
        }
        if let Action::Edit(edit) = action {
            self.preview = None;
            if matches!(edit, Edit::Indicators) {
                self.markers = !self.markers;
                self.publish(cx);
            }
            let suggest = matches!(edit, Edit::Pair) && !self.form.pair;
            self.form.edit(edit);
            if suggest
                && let Some(state) = &self.state
                && let Some(pair) = state
                    .attached
                    .as_ref()
                    .and_then(agent_hub::client::teams::writable_pair)
                && let Some(office) = &state.office
            {
                let mut groups = specialists(office, &self.form.group);
                for (route, repo) in self.form.routes.iter_mut().zip(pair) {
                    route.0 = repo.repository_id.clone();
                    route.1 = groups
                        .next()
                        .map(|team| team.group.clone())
                        .unwrap_or_default();
                }
            }
            cx.notify();
            return;
        }
        let source = self.source.read(cx);
        let Some(selection) = source.working_selection(cx) else {
            return;
        };
        let remote = selection.machine != "local";
        let root = selection.canonical_root.clone();
        let valid = self.valid.clone();
        if !matches!(action, Action::Poll) {
            self.error = None;
        }
        let endpoint = source.endpoint(&selection, cx);
        let receipts = self.receipts.clone();
        let recovery = self
            .recovery
            .or_else(|| self.session.as_ref().and_then(Session::pending));
        let opening = matches!(&action,Action::Select(id) if self.task.as_ref()!=Some(id));
        if opening || matches!(action, Action::Access(_) | Action::Discover) {
            self.form = Form::default();
            self.fields = None;
            self.expiry = None;
            HubIndicators::replace(self.owner, None, cx);
        }
        let poll = matches!(action, Action::Poll);
        if !poll {
            self.preview = None;
        }
        if matches!(action, Action::Discover) {
            self.busy = true;
            self.session = None;
            self.scopes.clear();
            self.state = None;
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let endpoint = endpoint?;
                        anyhow::Ok((
                            Scope::discover(&endpoint)?,
                            receipts.operation(&endpoint, &root)?,
                        ))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.busy = false;
                    if !this.current(cx) {
                        return;
                    }
                    match result {
                        Ok((scopes, pending)) => {
                            this.scopes = scopes;
                            this.recovery = pending;
                        }
                        Err(_) => {
                            this.error = Some(
                                "Could not refresh data. Check access, project and Hub version.",
                            )
                        }
                    }
                    cx.notify();
                })
                .log_err();
            })
            .detach();
            return;
        }
        if let Action::Open(id, in_copy, relative) = action {
            let Some((_, binding)) = self.copies.iter().find(|(key, _)| key == &id) else {
                return;
            };
            let binding = binding.clone();
            self.busy = true;
            cx.spawn(async move |this, cx| {
                let path = cx
                    .background_spawn(async move {
                        let folder = binding.folder(&root, &id, in_copy)?;
                        let mut targets = vec![folder];
                        if let Some(relative) = relative {
                            targets.push(binding.resolve(
                                &root,
                                &id,
                                Path::new(&relative),
                                in_copy,
                            )?);
                        }
                        anyhow::Ok(targets)
                    })
                    .await;
                let result = async {
                    let path = path?;
                    let open = this.update(cx, |this, cx| {
                        anyhow::ensure!(this.current(cx), "Project changed");
                        let owner = this
                            .source
                            .read(cx)
                            .owner
                            .upgrade()
                            .ok_or_else(|| anyhow::anyhow!("Window closed"))?;
                        anyhow::Ok(workspace::open_paths(
                            &path,
                            owner.read(cx).app_state().clone(),
                            workspace::OpenOptions {
                                open_mode: workspace::OpenMode::NewWindow,
                                ..Default::default()
                            },
                            cx,
                        ))
                    })??;
                    let result = open.await?;
                    for item in result.opened_items.into_iter().flatten() {
                        item?;
                    }
                    anyhow::Ok(())
                }
                .await;
                this.update(cx, |this, cx| {
                    this.busy = false;
                    if result.is_err() {
                        this.error = Some("Copy unavailable or replaced");
                    }
                    cx.notify();
                })
                .log_err();
            })
            .detach();
            return;
        }
        if let Action::Select(id) = &action {
            self.task = Some(id.clone());
        }
        if matches!(action, Action::Access(_)) {
            self.task = None;
        }
        let task = self.task.clone();
        let confirming_plan = matches!(action, Action::Confirm(_));
        let prior = self.session.take();
        self.busy = true;
        if !poll {
            self.state = None;
            self.copies.clear();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut session = match action {
                        Action::Access(scope) => {
                            Session::open(endpoint?, &root, valid, scope, receipts)?
                        }
                        Action::Recover => receipts.restore(
                            endpoint?,
                            &root,
                            valid,
                            recovery.ok_or_else(|| anyhow::anyhow!("No operation"))?,
                        )?,
                        _ => prior.ok_or_else(|| anyhow::anyhow!("No session"))?,
                    };
                    let confirming = matches!(action, Action::Confirm(_) | Action::Preview(_));
                    let work = (|| -> anyhow::Result<_> {
                        let preview = match action {
                            Action::Office => {
                                session.open_office()?;
                                None
                            }
                            Action::Preview(draft) => Some(session.preview(*draft)?),
                            Action::Confirm(id) => {
                                session.confirm(task.as_deref(), &id)?;
                                None
                            }
                            Action::Stop(plan) => {
                                session.stop(&plan)?;
                                None
                            }
                            Action::Respond(request, response) => {
                                session.respond(*request, response)?;
                                None
                            }
                            Action::Recover => {
                                session.recover()?;
                                None
                            }
                            _ => None,
                        };
                        let state = session.read(task.as_deref())?;
                        let proposal = session.proposal(&state);
                        anyhow::ensure!(preview.is_none() || proposal.is_some(), "Preview expired");
                        Ok((state, proposal))
                    })();
                    let (state, preview, failure) = match work {
                        Ok((state, preview)) => (state, preview, None),
                        Err(error) if session.pending().is_some() => {
                            return anyhow::Ok((session, None, None, Vec::new(), Some(error)));
                        }
                        Err(error) if error.is::<WrongProject>() => return Err(error),
                        Err(error) if confirming => {
                            session.discard_preview();
                            (session.read(task.as_deref())?, None, Some(error))
                        }
                        Err(error) => return Err(error),
                    };
                    let mut copies = Vec::new();
                    for repo in state
                        .attached
                        .iter()
                        .chain(state.catalog.iter())
                        .flat_map(|catalog| &catalog.repositories)
                    {
                        let id = &repo.repository_id;
                        if copies.iter().any(|(existing, _)| existing == id) {
                            continue;
                        }
                        if !remote
                            && let Ok(binding) = Repository::capture(
                                &root,
                                id,
                                Path::new(&repo.root),
                                repo.worktree.as_deref().map(Path::new),
                            )
                        {
                            copies.push((id.clone(), binding));
                        }
                    }
                    anyhow::Ok((session, Some(state), preview, copies, failure))
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if !this.current(cx) {
                    return;
                }
                if result.is_err() {
                    this.state = None;
                    this.preview = None;
                    this.copies.clear();
                }
                match result {
                    Ok((mut session, state, preview, copies, failure)) => {
                        if opening
                            && let Some(catalog) =
                                state.as_ref().and_then(|state| state.attached.as_ref())
                            && let Some(mode) = catalog.mode.as_deref()
                        {
                            this.form.agent = mode == "agent";
                            this.form.items = catalog
                                .repositories
                                .iter()
                                .map(|repo| (repo.repository_id.clone(), repo.read_only))
                                .collect();
                        }
                        this.next_refresh = Instant::now() + Duration::from_secs(5);
                        if !poll
                            || !this.form.stop.as_ref().is_some_and(|shown| {
                                state
                                    .as_ref()
                                    .and_then(|state| state.plan.as_ref())
                                    .is_some_and(|plan| {
                                        agent_hub::client::teams::same_attempt(shown, plan)
                                    })
                            })
                        {
                            this.form.stop = None;
                        }
                        if poll && this.preview.is_some() && preview.is_none() {
                            this.error = Some(
                                "The plan changed. Review the current data and preview again.",
                            );
                            session.discard_preview();
                        }
                        if !poll || this.preview.is_some() {
                            this.preview = preview;
                        }
                        if let Some(plan) = state.as_ref().and_then(|state| state.plan.as_ref()) {
                            this.form.steps.retain(|index| {
                                plan.steps
                                    .get(*index)
                                    .is_some_and(|item| item.state == "pending")
                            });
                        }
                        if failure
                            .as_ref()
                            .is_some_and(|error| error.is::<WrongProject>())
                        {
                            this.error = Some(WRONG_PROJECT);
                        } else if failure.is_some() {
                            this.error = Some(if confirming_plan && state.is_some() {
                                "Confirmation failed. Review the current data and preview again."
                            } else {
                                "Action unavailable. Refresh the plan and check permissions."
                            });
                        }

                        this.recovery = session.pending();
                        this.session = Some(session);
                        this.state = state;
                        this.copies = copies;
                    }
                    Err(error) if error.is::<WrongProject>() => this.error = Some(WRONG_PROJECT),
                    Err(error)
                        if error.is::<agent_hub::client::git_preview::AccessRefused>()
                            || error.to_string() == "Access denied" =>
                    {
                        this.error = Some(if this.source.read(cx).project.read(cx).is_remote() {
                            "Remote Hub did not grant the requested permissions."
                        } else {
                            "Desktop did not grant the requested permissions."
                        })
                    }
                    Err(_) => {
                        this.error =
                            Some("Could not refresh data. Check access, project and Hub version.")
                    }
                }
                this.publish(cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
}

impl Render for Tab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let tr = |text: &'static str| language.translate(text);
        let mut body = v_flex()
            .gap_2()
            .w_full()
            .flex_none()
            .child(Label::new(tr("Team execution · Alpha")).color(Color::Warning));
        if !self.current(cx) {
            return body.child(Label::new(tr("Team plans and repository selection require Hub IPC 1.8. Individual tasks are still available.")));
        }
        if self.busy && self.state.is_none() {
            return body.child(Label::new(tr("Waiting for Hub…")));
        }
        if self.fields.is_none() && self.form.pair {
            self.fields = Some(std::array::from_fn(|_| {
                [
                    field("Title", 1, _window, cx),
                    field("Instructions", 3, _window, cx),
                    field("Expected result", 2, _window, cx),
                ]
            }));
        }
        let request = self.state.as_ref().and_then(|state| state.requests.first());
        let identity = request.and_then(|item| serde_json::to_value(item).log_err());
        if identity != self.form.request {
            self.form.request = identity;
            self.form.answers = request
                .into_iter()
                .flat_map(|item| &item.questions)
                .map(|question| {
                    (
                        BTreeSet::new(),
                        question
                            .free_input
                            .then(|| field("Type an answer", 2, _window, cx)),
                    )
                })
                .collect();
        }
        let mut index = 0usize;
        let mut button = |title: String, action: Action| {
            index += 1;
            Button::new(("teams", index), title)
                .tab_index(index as isize)
                .on_click(cx.listener(move |this, _, _window, cx| {
                    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                    if let Action::Open(id, copy, path) = &action
                        && !this.source.read(cx).project.read(cx).is_local()
                    {
                        this.visit_remote(id.clone(), *copy, path.clone(), _window, cx);
                        return;
                    }
                    this.act(action.clone(), cx)
                }))
        };
        if let Some(error) = self.error {
            body = body.child(Label::new(tr(error)).color(Color::Warning));
        }
        if let Some(operation) = self
            .recovery
            .or_else(|| self.session.as_ref().and_then(Session::pending))
        {
            return body.child(Label::new(operation.to_string())).child(button(
                tr("Check receipt with renewed access").into(),
                Action::Recover,
            ));
        }
        let Some(state) = &self.state else {
            body = body.child(button(tr("Refresh team data").into(), Action::Discover));
            if self.scopes.is_empty() {
                return body.child(Label::new(tr("Team plans and repository selection require Hub IPC 1.8. Individual tasks are still available.")));
            }
            if !self.scopes.contains(&Scope::Both) {
                body = body.child(Label::new(tr(
                    "This Hub does not offer all requested capabilities.",
                )));
            }
            body=body.child(Label::new(tr("Access includes reading and writing tasks and preparing Git copies. Team access also includes answering requests.")).size(LabelSize::Small));
            for scope in &self.scopes {
                let title = match scope {
                    Scope::Teams => "Request team access",
                    Scope::Repositories => "Request repository access",
                    Scope::Both => "Request both permissions",
                };
                body = body.child(button(tr(title).into(), Action::Access(*scope)));
            }
            return body;
        };
        body = body
            .child(button(tr("Refresh team data").into(), Action::Refresh))
            .child(button(
                tr("Change team permissions").into(),
                Action::Discover,
            ));
        if let Some(office) = &state.office {
            if !office.enabled {
                body = body.child(Label::new(tr(
                    if self.source.read(cx).project.read(cx).is_remote() {
                        "Teams are disabled on the remote Hub."
                    } else {
                        "Teams are disabled in Hub Desktop."
                    },
                )));
            }
            if self.source.read(cx).project.read(cx).is_local()
                && office.enabled
                && allows(&office.allowed_actions, "desktop.open")
            {
                body = body.child(button(tr("Open office").into(), Action::Office));
            }
        }
        for card in &state.cards {
            if allows(&card.allowed_actions, "teams.plan")
                || allows(&card.allowed_actions, "repositories.list")
            {
                body = body.child(
                    button(
                        format!("#{} · {}", card.task_id, card.title),
                        Action::Select(card.task_id.clone()),
                    )
                    .toggle_state(self.task.as_ref() == Some(&card.task_id)),
                );
            }
        }
        let parent = self
            .source
            .read(cx)
            .working_selection(cx)
            .map(|selection| selection.canonical_root)
            .unwrap_or_default();
        if let Some((draft, preview)) = &self.preview {
            return preview_view(
                draft,
                preview,
                state.plan.as_ref(),
                language,
                &parent,
                self.full_ids,
            )
            .child(
                button(tr("Full repository IDs").into(), Action::Details)
                    .toggle_state(self.full_ids),
            )
            .child(button(
                tr("Confirm this plan").into(),
                Action::Confirm(preview.preview_id.clone()),
            ))
            .child(button(tr("Back to plan").into(), Action::Edit(Edit::Back)));
        }
        if let Some(item) = request {
            body = body.child(Label::new(format!("#{} · {}", item.task_id, item.text)));
            for (name, value) in [
                ("Initiated by", item.initiator.as_deref()),
                ("Working directory", item.cwd.as_deref()),
                ("Requested tool", item.tool.as_deref()),
                ("Requested action", item.command.as_deref()),
                ("Respond by", Some(item.deadline.as_str())),
            ] {
                if let Some(value) = value {
                    body = body.child(Label::new(format!("{} · {value}", tr(name))));
                }
            }
            if item.kind == Decision::Approval {
                for (allow, title) in [(false, "Deny"), (true, "Allow this request once")] {
                    if allow
                        && [&item.command, &item.cwd, &item.initiator]
                            .iter()
                            .any(|field| field.as_ref().is_none_or(|value| value.trim().is_empty()))
                    {
                        continue;
                    }
                    body = body.child(button(
                        tr(title).into(),
                        Action::Respond(Box::new(item.clone()), Response::Approve(allow)),
                    ));
                }
            } else if item.kind == Decision::Question {
                let mut answers = Vec::new();
                for (index, (question, (selected, input))) in
                    item.questions.iter().zip(&self.form.answers).enumerate()
                {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        question.header, question.text
                    )));
                    for (position, option) in question.options.iter().enumerate() {
                        body = body
                            .child(
                                button(
                                    option.label.clone(),
                                    Action::Edit(Edit::Choose(index, position, question.multiple)),
                                )
                                .toggle_state(selected.contains(&position)),
                            )
                            .child(Label::new(option.description.clone()));
                    }
                    if let Some(input) = input {
                        body = body.child(input.clone());
                    }
                    let typed = input
                        .as_ref()
                        .map(|editor| editor.read(cx).text(cx))
                        .unwrap_or_default();
                    answers.push(if typed.trim().is_empty() {
                        selected
                            .iter()
                            .filter_map(|index| question.options.get(*index))
                            .map(|choice| choice.label.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    } else {
                        typed
                    });
                }
                body = body.child(button(
                    tr("Submit team answers").into(),
                    Action::Respond(Box::new(item.clone()), Response::Answers(answers)),
                ));
            }
        }
        if state.catalog.is_some() {
            body = body.child(
                button(tr("Full repository IDs").into(), Action::Details)
                    .toggle_state(self.full_ids),
            );
        }
        if let Some(attached) = &state.attached {
            if self.source.read(cx).project.read(cx).is_remote()
                && !self.task.as_deref().is_some_and(|task| {
                    attached
                        .repositories
                        .iter()
                        .any(|repo| state.ssh_copy_confirmed(&parent, task, repo))
                })
            {
                body=body.child(Label::new(tr("File indicators require a working copy confirmed by the remote Hub for this task.")));
            } else {
                body = body.child(
                    button(
                        tr("Show file indicators").into(),
                        Action::Edit(Edit::Indicators),
                    )
                    .toggle_state(self.markers),
                );
            }
        }
        if let (Some(task), Some(attached), Some(catalog)) =
            (&self.task, &state.attached, &state.catalog)
            && allows(&attached.allowed_actions, "tasks.set_repositories")
            && let Some(revision) = attached.revision
        {
            body = body.child(Label::new(tr("Select repositories")));
            for (agent, title) in [
                (false, "Manual selection"),
                (true, "Agent selection within the list"),
            ] {
                body = body.child(
                    button(tr(title).into(), Action::Edit(Edit::Mode(agent)))
                        .toggle_state(agent == self.form.agent),
                );
            }
            for repo in &catalog.repositories {
                let id = &repo.repository_id;
                body = body.child(Label::new(repository_label(
                    &parent,
                    &repo.root,
                    id,
                    self.full_ids,
                )));
                for (read_only, title) in [(false, "Writable copy"), (true, "Read only")] {
                    if !read_only && repo.read_only {
                        continue;
                    }
                    let chosen = self.form.items.get(id) == Some(&read_only);
                    body = body.child(
                        button(
                            tr(title).into(),
                            Action::Edit(Edit::Item(id.clone(), (!chosen).then_some(read_only))),
                        )
                        .toggle_state(chosen),
                    );
                }
            }
            if !self.form.items.is_empty() {
                let query = RepositoryPreview {
                    project_id: attached.project_id.clone(),
                    task_id: task.clone(),
                    expected_revision: revision,
                    rules_revision: attached.rules_revision,
                    mode: if self.form.agent { "agent" } else { "manual" }.into(),
                    items: self
                        .form
                        .items
                        .iter()
                        .map(|(id, read_only)| Item {
                            repository_id: id.clone(),
                            read_only: *read_only,
                        })
                        .collect(),
                };
                body = body.child(button(
                    tr("Preview repository selection").into(),
                    Action::Preview(Box::new(Draft::Selection(query))),
                ));
            }
        }
        if let (Some(plan), Some(office)) = (&state.plan, &state.office)
            && office.enabled
        {
            if allows(&plan.allowed_actions, "tasks.stop") && plan.run_token.is_some() {
                if let Some(shown) = &self.form.stop {
                    body = body
                        .child(button(
                            tr("Confirm group stop").into(),
                            Action::Stop(shown.clone()),
                        ))
                        .child(button(
                            tr("Back to plan").into(),
                            Action::Edit(Edit::Stop(None)),
                        ));
                } else {
                    body = body.child(button(
                        tr("Stop the group").into(),
                        Action::Edit(Edit::Stop(Some(Box::new(plan.clone())))),
                    ));
                }
            }
            let known = agent_hub::client::teams::known_plan(plan);
            let start = known && allows(&plan.allowed_actions, "teams.start");
            let resume = known && allows(&plan.allowed_actions, "teams.resume");
            let handoff = known && allows(&plan.allowed_actions, "teams.handoff");
            if start || resume || handoff {
                let group = plan
                    .group
                    .as_ref()
                    .filter(|_| !start)
                    .unwrap_or(&self.form.group);
                body = body.child(Label::new(format!("{} · {group}", tr("Team floor"))));
                if start {
                    for team in office.teams.iter().filter(|team| team.available) {
                        body = body.child(
                            button(
                                team.group.clone(),
                                Action::Edit(Edit::Group(team.group.clone())),
                            )
                            .toggle_state(group == &team.group),
                        );
                    }
                }
                body = body.child(Label::new(tr("Dispatch")));
                for dispatch in plan.dispatches.iter().filter(|_| start) {
                    body = body.child(
                        button(
                            term(language, dispatch),
                            Action::Edit(Edit::Dispatch(dispatch.clone())),
                        )
                        .toggle_state(self.form.dispatch == *dispatch),
                    );
                }
                let preview = |action: &str,
                               steps: Vec<Step>,
                               step: Option<usize>,
                               transfer: Option<Transfer>| {
                    Action::Preview(Box::new(Draft::Team(TeamPreview {
                        project_id: plan.project_id.clone(),
                        task_id: plan.task_id.clone(),
                        expected_revision: plan.revision,
                        rules_revision: plan.rules_revision,
                        action: action.into(),
                        group: group.clone(),
                        dispatch: self.form.dispatch.clone(),
                        steps,
                        step,
                        transfer,
                        run_token: plan.run_token.clone(),
                    })))
                };
                if !group.is_empty() && allows(&plan.dispatches, &self.form.dispatch) {
                    if start {
                        let mut steps = Vec::new();
                        if self.form.dispatch == "parallel"
                            && let Some(catalog) = &state.attached
                            && agent_hub::client::teams::writable_pair(catalog).is_some()
                            && specialists(office, &self.form.group).count() >= 2
                        {
                            body = body.child(
                                button(
                                    tr("Two independent steps").into(),
                                    Action::Edit(Edit::Pair),
                                )
                                .toggle_state(self.form.pair),
                            );
                            if self.form.pair
                                && let Some(fields) = &self.fields
                            {
                                for (index, ((repo, group), [title, instruction, expected])) in
                                    self.form.routes.iter().zip(fields).enumerate()
                                {
                                    body = body.child(Label::new(format!(
                                        "{} {index}",
                                        tr("Parallel step")
                                    )));
                                    for item in
                                        catalog.repositories.iter().filter(|item| !item.read_only)
                                    {
                                        body =
                                            body.child(
                                                button(
                                                    repository_label(
                                                        &parent,
                                                        &item.root,
                                                        &item.repository_id,
                                                        false,
                                                    ),
                                                    Action::Edit(Edit::Route(
                                                        index,
                                                        item.repository_id.clone(),
                                                        false,
                                                    )),
                                                )
                                                .toggle_state(repo == &item.repository_id)
                                                .tooltip(ui::Tooltip::text(format!(
                                                    "{}\n{}",
                                                    item.root, item.repository_id
                                                ))),
                                            );
                                    }
                                    if let Some(selected) = catalog
                                        .repositories
                                        .iter()
                                        .find(|item| &item.repository_id == repo)
                                    {
                                        body = body.child(Label::new(selected.root.clone()));
                                    }
                                    for team in specialists(office, &self.form.group) {
                                        body = body.child(
                                            button(
                                                team.group.clone(),
                                                Action::Edit(Edit::Route(
                                                    index,
                                                    team.group.clone(),
                                                    true,
                                                )),
                                            )
                                            .toggle_state(group == &team.group),
                                        );
                                    }
                                    for editor in [title, instruction, expected] {
                                        body = body.child(div().w_full().child(editor.clone()));
                                    }
                                    steps.push(Step {
                                        title: title.read(cx).text(cx),
                                        instruction: instruction.read(cx).text(cx),
                                        expected_result: expected.read(cx).text(cx),
                                        group: group.clone(),
                                        repository_id: Some(repo.clone()),
                                        depends_on: Vec::new(),
                                    });
                                }
                            }
                        }
                        let incomplete = self.form.dispatch == "parallel"
                            && (self.form.pair
                                || state.attached.as_ref().is_some_and(|catalog| {
                                    matches!(catalog.mode.as_deref(), Some("agent" | "manual"))
                                }))
                            && steps.len() != 2;
                        body = body.child(
                            button(
                                tr("Preview team launch").into(),
                                preview("teams.start", steps, None, None),
                            )
                            .disabled(incomplete),
                        );
                    }
                }
                if resume {
                    for &step in &plan.resume_steps {
                        if let Ok(query) = plan.resume_preview(step) {
                            let label = agent_hub::client::teams::resume_label(plan, step);
                            body = body.child(Label::new(tr(label))).child(
                                button(
                                    format!("{} {step}", tr("Continue from step")),
                                    Action::Preview(Box::new(Draft::Team(query))),
                                )
                                .toggle_state(Some(step) == plan.next_step),
                            );
                        }
                    }
                }
                if handoff && let Some(dispatch) = &plan.dispatch {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        tr("Dispatch"),
                        term(language, dispatch)
                    )));
                    if let Some(transfer) = &plan.transfer
                        && let Ok(query) = plan.handoff_preview(None)
                    {
                        body = body
                            .child(Label::new(format!("→ {}", transfer.target)))
                            .child(button(
                                tr("Cancel transfer").into(),
                                Action::Preview(Box::new(Draft::Team(query))),
                            ));
                    }
                    for team in office
                        .teams
                        .iter()
                        .filter(|team| agent_hub::client::teams::handoff_candidate(plan, team))
                    {
                        body = body.child(
                            button(
                                format!("→ {}", team.group),
                                Action::Edit(Edit::Target(team.group.clone())),
                            )
                            .toggle_state(self.form.target == team.group),
                        );
                    }
                    for item in plan.steps.iter().filter(|item| item.state == "pending") {
                        body = body.child(
                            button(
                                format!("{} · {}", item.index, item.step.title),
                                Action::Edit(Edit::Step(item.index)),
                            )
                            .toggle_state(self.form.steps.contains(&item.index)),
                        );
                    }
                    if !self.form.target.is_empty() {
                        let selected = !self.form.steps.is_empty();
                        let transfer = Transfer {
                            target: self.form.target.clone(),
                            steps: selected.then(|| self.form.steps.iter().copied().collect()),
                        };
                        if let Ok(query) = plan.handoff_preview(Some(transfer)) {
                            body = body.child(button(
                                tr(if selected {
                                    "Assign selected steps"
                                } else {
                                    "Transfer remaining steps"
                                })
                                .into(),
                                Action::Preview(Box::new(Draft::Team(query))),
                            ));
                        }
                    }
                }
            }
        }
        if let Some(plan) = &state.plan {
            body = body.child(Label::new(format!(
                "{} · {}",
                tr("Plan steps"),
                term(language, &plan.stage)
            )));
            if plan.wait_reason.as_deref() != Some("team_isolation_unavailable") {
                body = body.child(Label::new(tr(TEAM_ISOLATION)).color(Color::Warning));
            }
            if let Some(reason) = &plan.wait_reason {
                body = body.child(Label::new(format!(
                    "{} · {}",
                    tr("Waiting for"),
                    wait_label(language, reason)
                )));
            }
            for item in &plan.steps {
                let step = &item.step;
                body = body
                    .child(Label::new(format!(
                        "{} · {} · {} · {} · {}",
                        item.index,
                        step.title,
                        step.group,
                        HubObservation::backend_label(
                            item.backend.as_deref().unwrap_or_default(),
                            language
                        ),
                        term(language, &item.state)
                    )))
                    .child(Label::new(format!(
                        "{} · {}",
                        step.instruction, step.expected_result
                    )));
                if let Some(id) = &step.repository_id
                    && let Some(repo) = state.attached.as_ref().and_then(|catalog| {
                        catalog
                            .repositories
                            .iter()
                            .find(|item| &item.repository_id == id)
                    })
                {
                    body = body.child(Label::new(repository_label(
                        &parent,
                        &repo.root,
                        id,
                        self.full_ids,
                    )));
                }
                if !step.depends_on.is_empty() {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        tr("Depends on steps"),
                        step.depends_on
                            .iter()
                            .map(usize::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
                if let Some(result) = &item.result {
                    body = body.child(Label::new(result.clone()));
                }
            }
            if let Some(result) = &plan.result {
                body = body.child(Label::new(result.clone()));
            }
        }
        if let Some(catalog) = state.attached.as_ref().or(state.catalog.as_ref()) {
            body = body.child(Label::new(tr("Project repositories")));
            if let Some(mode) = catalog.mode.as_deref() {
                body = body.child(Label::new(
                    match mode {
                        "agent" => tr("Agent selection within the list"),
                        "manual" => tr("Manual selection"),
                        other => other,
                    }
                    .to_owned(),
                ));
            }
            for repo in &catalog.repositories {
                let id = &repo.repository_id;
                body = body.child(Label::new(repository_label(
                    &parent,
                    &repo.root,
                    id,
                    self.full_ids,
                )));
                if catalog.mode.is_some() {
                    body = body.child(Label::new(tr(if repo.read_only {
                        "Read only"
                    } else {
                        "Writable copy"
                    })));
                }
                if let Some(path) = &repo.worktree {
                    body = body.child(Label::new(path.clone()));
                }
                body = body.child(Label::new(format!(
                    "{} · {}",
                    repo.branch.as_deref().unwrap_or("—"),
                    repo.base_sha.as_deref().unwrap_or("—")
                )));
                if !self.source.read(cx).project.read(cx).is_local()
                    || self.copies.iter().any(|(key, _)| key == id)
                {
                    body = body.child(button(
                        tr("Open original repository").into(),
                        Action::Open(id.clone(), false, None),
                    ));
                    if repo.worktree.is_some() {
                        body = body.child(button(
                            tr("Open task copy").into(),
                            Action::Open(id.clone(), true, None),
                        ));
                    }
                } else {
                    body = body.child(Label::new(tr("Copy unavailable or replaced")));
                }
                for check in &repo.checks {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        tr(if check.passed {
                            "Check passed"
                        } else {
                            "Check failed"
                        }),
                        check.command
                    )));
                }
                if !repo.complete {
                    body = body.child(Label::new(tr("Incomplete change list")));
                }
                for change in &repo.changes {
                    if repo.worktree.is_some()
                        && (!self.source.read(cx).project.read(cx).is_local()
                            || self.copies.iter().any(|(key, _)| key == id))
                    {
                        body = body.child(button(
                            change.path.clone(),
                            Action::Open(id.clone(), true, Some(change.path.clone())),
                        ));
                    }
                    body = body.child(Label::new(format!(
                        "{} · {} · {}",
                        change.path,
                        HubObservation::backend_label(&change.backend, language),
                        change.source
                    )));
                }
            }
        }
        for team in state.office.iter().flat_map(|office| &office.teams) {
            body = body.child(Label::new(format!(
                "{} · {} · {}",
                term(language, &team.group),
                team.name,
                format_args!(
                    "{} · {}",
                    team.specialty,
                    availability(language, team.available)
                )
            )));
            if let Some(reason) = &team.reason {
                body = body.child(Label::new(wait_label(language, reason)));
            }
            for role in &team.roles {
                body = body.child(Label::new(role_description(language, role)));
            }
        }
        body
    }
}

const TEAM_ISOLATION: &str = "Team start, resume and handoff are unavailable. The OS cannot guarantee write protection for all roles.";

fn role_description(language: UiLanguage, role: &Role) -> String {
    let tr = |text: &'static str| language.translate(text);
    let flag = |value| if value { tr("Yes") } else { tr("No") };
    let effective = role.effective.as_ref().filter(|_| role.available);
    let mut text = format!(
        "{} · {} · {} · {}\nCLI · {} · {} · {}\n{} · {} · {} · {}",
        term(language, &role.role),
        availability(language, role.available),
        role.backend,
        tr("Provider unknown"),
        role.cli.as_deref().unwrap_or("—"),
        tr("Model"),
        role.model.as_deref().unwrap_or("—"),
        tr("Mode"),
        effective
            .map(|value| value.mode.as_str())
            .or(role.mode.as_deref())
            .unwrap_or("—"),
        tr("Effort"),
        role.effort.as_deref().unwrap_or("—")
    );
    if let Some(policy) = effective {
        text.push_str(&format!(
            "\n{}\n{} · {} · {} · {}\n{} · {}",
            tr("Role CLI settings only. Team execution is blocked."),
            tr("Approval"),
            policy.approval,
            tr("Network"),
            flag(policy.network),
            tr("Source writable"),
            flag(policy.source_writable)
        ));
    } else if role.available {
        text.push('\n');
        text.push_str(tr("Role approval and access are unknown."));
    }
    text
}

#[test]
fn team_role_settings_distinguish_approval_and_absent_policy() -> anyhow::Result<()> {
    let mut role: Role = serde_json::from_value(
        serde_json::json!({"backend":"pi","role":"developer","mode":"max","available":true}),
    )?;
    for language in [UiLanguage::English, UiLanguage::Russian] {
        role.effective = None;
        let unknown = role_description(language, &role);
        assert!(unknown.contains(language.translate("Role approval and access are unknown.")));
        for approval in ["default", "yolo"] {
            role.effective = Some(serde_json::from_value(
                serde_json::json!({"mode":"max","approval":approval,"network":true,"source_writable":true,"effort":null}),
            )?);
            let text = role_description(language, &role);
            for expected in [
                language.translate("Role CLI settings only. Team execution is blocked."),
                language.translate("Network"),
                language.translate("Source writable"),
                "max",
                approval,
            ] {
                assert!(text.contains(expected));
            }
        }
    }
    Ok(())
}

fn wait_label(language: UiLanguage, reason: &str) -> String {
    let label = match reason {
        "team_isolation_unavailable" => return language.translate(TEAM_ISOLATION).to_owned(),
        "approval" => "Waiting for team approval",
        "parallel" => "Parallel steps",
        "team_busy" => "Team busy",
        _ => return reason.to_owned(),
    };
    format!("{} ({reason})", language.translate(label))
}
fn term(language: UiLanguage, code: &str) -> String {
    let label = match code {
        "manual" => "Manual dispatch",
        "parallel" => "Parallel dispatch",
        "sequential" => "Sequential dispatch",
        "planner" => "Planner",
        "reviewer" => "Reviewer",
        "implementer" => "Implementer",
        "team" => "Team",
        "draft" => "Draft",
        "recovering" => "Recovering",
        "awaiting_acceptance" => "Awaiting acceptance",
        "planning" => "Planning",
        "executing" => "Executing",
        "interrupted" => "Interrupted",
        "pending" => "Pending",
        "running" => "Running",
        "completed" => "Completed",
        "failed" => "Failed",
        "cancelled" => "Cancelled",
        "stopped" => "Stopped",
        "waiting" => "Waiting",
        "blocked" => "Blocked",
        "skipped" => "Skipped",
        "checking" => "Checking",
        "reviewing" | "review" => "Reviewing",
        "verification" => "Checking",
        "ready" => "Ready",
        "paused" => "Paused",
        "done" => "Completed",
        "north" => "North",
        "south" => "South",
        "lobby" => "Lobby",
        _ => "Unknown status",
    };
    format!("{} ({code})", language.translate(label))
}
fn availability(language: UiLanguage, available: bool) -> &'static str {
    language.translate(if available {
        "Available"
    } else {
        "Unavailable"
    })
}
fn repository_label(parent: &Path, root: &str, id: &str, full: bool) -> String {
    let relative = Path::new(root)
        .strip_prefix(parent)
        .ok()
        .filter(|path| !path.as_os_str().is_empty())
        .and_then(Path::to_str)
        .unwrap_or(root);
    let suffix = if full {
        id
    } else {
        id.char_indices()
            .rev()
            .nth(9)
            .and_then(|(start, _)| id.get(start..))
            .unwrap_or(id)
    };
    if full {
        format!("{relative} · {root}\n{id}")
    } else {
        format!("{relative} · {suffix}")
    }
}
fn preview_view(
    draft: &Draft,
    preview: &Preview,
    plan: Option<&Plan>,
    language: UiLanguage,
    parent: &Path,
    full_ids: bool,
) -> Div {
    let tr = |text: &'static str| language.translate(text);
    let mut body = v_flex()
        .gap_2()
        .child(Label::new(format!(
            "{} · #{} · r{}",
            preview.action, preview.task_id, preview.revision.0
        )))
        .child(Label::new(preview.prompt.clone()));
    if let Draft::Team(query) = draft
        && let Some(step) = query.step
        && let Some(plan) = plan
    {
        body = body.child(
            Label::new(tr(agent_hub::client::teams::resume_label(plan, step)))
                .color(Color::Warning),
        );
    }
    for (name, value) in draft.choices() {
        let value = if matches!(name, "Dispatch" | "Team floor") {
            term(language, &value)
        } else {
            value
        };
        body = body.child(
            Label::new(format!("{} · {value}", tr(name))).weight(gpui::FontWeight::SEMIBOLD),
        );
    }
    for team in &preview.teams {
        body = body.child(Label::new(format!(
            "{} · {} · {}",
            format_args!(
                "{} · {} · {}",
                term(language, &team.group),
                team.name,
                availability(language, team.available)
            ),
            team.specialty,
            team.reason.as_deref().unwrap_or("—")
        )));
        for role in &team.roles {
            body = body.child(Label::new(role_description(language, role)));
        }
    }
    for (index, step) in preview.steps.iter().enumerate() {
        body = body.child(Label::new(format!(
            "{index} · {} · {} · {}\n{}\n{}",
            step.group,
            step.repository_id
                .as_deref()
                .map(|id| preview
                    .repositories
                    .iter()
                    .find(|repo| repo.repository_id == id)
                    .map(|repo| repository_label(parent, &repo.root, id, full_ids))
                    .unwrap_or_else(|| id.to_owned()))
                .unwrap_or_else(|| "—".into()),
            step.title,
            step.instruction,
            step.expected_result
        )));
    }
    for repo in &preview.repositories {
        body = body.child(Label::new(format!(
            "{} · {}\n{} · {}\n{} · {}\n{} · {}\nSHA · {}",
            repository_label(parent, &repo.root, &repo.repository_id, full_ids),
            tr(if repo.read_only {
                "Read only"
            } else {
                "Writable copy"
            }),
            tr("Repository root"),
            repo.root,
            tr("Working directory"),
            repo.worktree.as_deref().unwrap_or("—"),
            tr("Git branch"),
            repo.branch.as_deref().unwrap_or("—"),
            repo.base_sha.as_deref().unwrap_or("—")
        )));
    }
    for (heading, lines) in [
        ("Project checks", &preview.checks),
        ("Limitations", &preview.limitations),
    ] {
        if !lines.is_empty() {
            body = body
                .child(Label::new(tr(heading)))
                .child(Label::new(lines.join("\n")));
        }
    }
    body
}

#[cfg(all(test, feature = "ferron-tests"))]
#[gpui::test]
async fn indicator_cleared_on_disconnect(cx: &mut gpui::TestAppContext) {
    use project::{FakeFs, Project};
    use settings::{Settings, SettingsStore};
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        project::DisableAiSettings::register(cx);
        crate::init(cx);
    });
    let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let (multi, window_context) = cx.add_window_view(|window, cx| {
        workspace::MultiWorkspace::test_new(project.clone(), window, cx)
    });
    let owner = multi.read_with(window_context, |workspace, _| workspace.workspace().clone());
    let source = cx.new(|cx| Subscription::new(project, None, owner.clone(), cx));
    let tab = cx.new(|cx| {
        Tab::new(
            source.clone(),
            uuid::Uuid::new_v4(),
            Receipts::default(),
            cx,
        )
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let mut paths = HubPaths::default();
        paths.changes.insert(
            "/project/src/main.rs".into(),
            vec![HubObservation {
                task: "7".into(),
                repository: "alpha".into(),
                backend: "unknown".into(),
                worktree: "/copy".into(),
                observed_ms: HubIndicators::now_ms().expect("clock"),
            }],
        );
        HubIndicators::replace(owner.entity_id(), Some(paths), cx);
        HubIndicators::replace(multi.entity_id(), Some(HubPaths::default()), cx);
        assert!(
            cx.global::<HubIndicators>()
                .0
                .contains_key(&owner.entity_id())
        );
        source.update(cx, |source, cx| {
            source.session = None;
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!tab.read(cx).current(cx));
        let store = &cx.global::<HubIndicators>().0;
        assert!(!store.contains_key(&owner.entity_id()));
        assert!(store.contains_key(&multi.entity_id()));
    });
}
