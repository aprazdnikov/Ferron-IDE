use super::*;
use agent_hub::client::{
    acp::{Chat, OpenChat},
    collaboration::{Feature, Selection, Session, TaskOptions, TemplatePlan, Version, wire as api},
};
use anyhow::{Context as _, Result, ensure};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ButtonAction {
    Access(Feature),
    GitAccess(Feature),
    FreshChat,
    NewChat(bool),
    Back,
    Field(usize),
    Agent(String),
    Reviewer(String),
    Mode(String),
    Verification,
    Run(u32),
    Include,
    Opinion(bool),
    Edit(usize),
    Preview,
    Confirm,
    Remove(usize),
    Delete,
    Refresh,
    Regrant,
    Adopt(usize),
    FinishManual,
    Recover,
}
use ButtonAction as Click;

#[derive(Default)]
struct Data {
    parent: Option<String>,
    result: Option<String>,
    agents: Vec<String>,
    exhausted: Option<String>,
    catalog: Vec<Version>,
    runs: Vec<u32>,
    actions: Vec<String>,
    revision: u64,
    rules: u64,
}
enum Output {
    Loaded(Data),
    Chat(Arc<Chat>, Option<String>),
    Plan(api::Plan),
    Opinion(Box<api::OpinionPlan>),
    Template(TemplatePlan),
    Saved(String),
}
enum Job {
    Load(bool),
    Preview(Selection),
    PreviewOpinion(u64),
    StartOpinion(String),
    Template(api::Template, u64),
    Confirm(String),
    Save(TemplatePlan),
    Delete(Version),
    Recover,
}
impl Job {
    fn execute(self, session: &mut Session, feature: Feature, id: &str) -> Result<Output> {
        Ok(match self {
            Self::Load(_) => {
                let mut data = Data {
                    rules: session.rules()?.rules_revision.0,
                    ..Default::default()
                };
                if feature == Feature::Templates {
                    data.agents = session
                        .agents()?
                        .into_iter()
                        .map(|agent| agent.backend)
                        .collect();
                    data.catalog = session.catalog()?;
                } else {
                    let detail = session.task(id)?;
                    if session.restricted_execution() && detail.task.opinion_of.is_some() {
                        data.parent = detail.task.opinion_of;
                        data.revision = detail.task.revision.0;
                        data.actions = detail.task.allowed_actions;
                        data.result = detail.opinion_result;
                        return Ok(Output::Loaded(data));
                    }
                    let (agents, exhausted) = session.alternatives(detail.backend.as_deref())?;
                    data.exhausted = exhausted;
                    data.agents = agents.into_iter().map(|agent| agent.backend).collect();
                    data.revision = detail.task.revision.0;
                    data.actions = detail.task.allowed_actions;
                    data.runs = detail
                        .attempts
                        .into_iter()
                        .map(|attempt| attempt.run.get())
                        .collect();
                }
                Output::Loaded(data)
            }
            Self::PreviewOpinion(revision) => {
                Output::Opinion(Box::new(session.preview_opinion(id, revision)?))
            }
            Self::StartOpinion(token) => Output::Saved(session.start_opinion(&token)?),
            Self::Preview(request) => Output::Plan(session.preview(request)?),
            Self::Template(template, revision) => {
                Output::Template(session.template(template, revision)?)
            }
            Self::Confirm(preview) => Output::Saved(session.confirm(&preview)?),
            Self::Save(plan) => Output::Saved(session.save(plan)?.template_id),
            Self::Delete(version) => Output::Saved(session.delete(&version)?.template_id),
            Self::Recover if feature == Feature::Templates => {
                Output::Saved(session.reconcile_template()?.template_id)
            }
            Self::Recover => Output::Saved(session.recover()?),
        })
    }
}

pub(super) struct FormState {
    git: bool,
    changed_chat: bool,
    no_history: bool,
    feature: Feature,
    valid: Arc<AtomicBool>,
    session: Option<Session>,
    id: String,
    data: Data,
    fields: [Entity<Editor>; 4],
    agent: String,
    mode: String,
    reviewer: String,
    verify: bool,
    opinion: bool,
    runs: Vec<u32>,
    fragment: Option<crate::context::Fragment>,
    preview: Option<Output>,
    values: [String; 4],
    deleting: Option<Version>,
    failed: bool,
    conflict: bool,
    needs_grant: bool,
    revision: u64,
    original: String,
    options: TaskOptions,
}
impl FormState {
    fn texts(&self, cx: &App) -> [String; 4] {
        self.fields
            .each_ref()
            .map(|editor| editor.read(cx).text(cx))
    }
    fn invalidate(&mut self) {
        self.preview = None;
        self.deleting = None;
        self.failed = false;
    }
}
impl Drop for Board {
    fn drop(&mut self) {
        self.close_extensions()
    }
}
impl Board {
    pub(super) fn close_extensions(&mut self) {
        if let Some(form) = self.collaboration.take() {
            form.valid.store(false, Ordering::Release);
        }
        for (id, chat) in self.chats.drain() {
            if let Some(saved) = chat.bookmark().log_err().flatten() {
                self.bookmarks.borrow_mut().insert(id, saved);
            }
            chat.revoke();
        }
    }
    pub(in crate::subscription) fn show_chat_task(
        &mut self,
        chat: &Arc<Chat>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(snapshot) = self.snapshot(cx)
            && self
                .chats
                .get(chat.task_id())
                .is_some_and(|known| Arc::ptr_eq(known, chat))
            && let Some(card) = snapshot
                .view
                .tasks
                .iter()
                .find(|row| row.task_id == chat.task_id())
            && self.git.is_none()
            && self.collaboration.is_none()
            && !self.busy
        {
            self.overview = false;
            self.open(Some(card), &snapshot, window, cx);
            cx.notify();
        }
    }
    fn chat_supported(&self, git: bool, cx: &App) -> bool {
        let source = self.source.read(cx);
        source.project.read(cx).is_local()
            && source
                .session
                .as_ref()
                .and_then(|session| session.state().welcome)
                .is_some_and(|welcome| {
                    agent_hub::client::connection::local_chat_supported(&welcome, git)
                })
    }
    fn can_start_fresh_chat(&self, snapshot: &Snapshot, git: bool, cx: &App) -> bool {
        let Some(card) = self.card(snapshot) else {
            return false;
        };
        self.editing
            && snapshot.writable
            && !snapshot.missing_policy
            && (!snapshot.restricted_execution || card.opinion_of.is_none())
            && !self.source.read(cx).project.read(cx).is_remote()
            && !card.archived
            && !(git && card.opinion_of.is_some())
            && snapshot
                .view
                .results
                .iter()
                .any(|attempt| attempt.task_id == card.task_id)
            && !snapshot
                .view
                .active
                .iter()
                .any(|active| active.task_id == card.task_id)
            && self.chat_supported(git, cx)
    }

    pub(super) fn extension_buttons(
        &self,
        snapshot: &Snapshot,
        route: &mut Route<Control>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let language = UiLanguage::current(cx);
        let tr = |original: &'static str| language.translate(original);
        let mut body = v_flex().gap_1();
        for (feature, label) in [
            (Feature::Templates, tr("Project templates")),
            (Feature::Chat, tr("ACP chat")),
            (Feature::Handoff, tr("Switch agent or get a second opinion")),
        ] {
            if feature == Feature::Chat && !self.chat_supported(false, cx) {
                continue;
            }
            if snapshot.restricted_execution
                && !(feature == Feature::Chat
                    && self
                        .card(snapshot)
                        .is_some_and(|card| !card.archived && card.opinion_of.is_none()))
                && !(feature == Feature::Handoff
                    && snapshot.native_execution.second_opinion
                    && self.card(snapshot).is_some_and(|card| {
                        card.opinion_of.is_some()
                            || card
                                .allowed_actions
                                .iter()
                                .any(|name| name == "tasks.second_opinion")
                    }))
            {
                continue;
            }
            if self.source.read(cx).project.read(cx).is_remote() {
                let required = match feature {
                    Feature::Chat => continue,
                    Feature::Handoff => "handoff",
                    Feature::Templates => "templates",
                };
                if !self
                    .source
                    .read(cx)
                    .session
                    .as_ref()
                    .and_then(|session| session.state().welcome)
                    .is_some_and(|welcome| welcome.capabilities.iter().any(|name| name == required))
                {
                    continue;
                }
            }
            if feature != Feature::Templates && (!self.editing || self.card(snapshot).is_none()) {
                continue;
            }
            if snapshot.restricted_execution && feature == Feature::Chat {
                body=body.child(Label::new(tr("ACP requires Claude in Workspace without Git or Workflow. Confirm each prompt separately.")));
            }
            let rights = match feature {
                Feature::Templates => "templates",
                Feature::Handoff => "handoff",
                Feature::Chat => "interactions + acp",
            };
            body = body
                .child(
                    Label::new(format!("tasks.read + tasks.write + {rights}"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(route.button(
                    Control::Collaborate(Click::Access(feature)),
                    Button::new(
                        ("collaboration", route.stops.len()),
                        if !snapshot.restricted_execution || feature == Feature::Chat {
                            label
                        } else {
                            if matches!(language, UiLanguage::Russian) {
                                "Второе мнение · доступ"
                            } else {
                                "Second opinion · access"
                            }
                        },
                    ),
                    window,
                    cx,
                ));
            if !snapshot.restricted_execution
                && feature != Feature::Templates
                && (feature != Feature::Chat || self.chat_supported(true, cx))
            {
                body = body.child(route.button(
                    Control::Collaborate(Click::GitAccess(feature)),
                    Button::new(
                        ("git-extension", route.stops.len()),
                        if feature == Feature::Chat {
                            "ACP + git.prepare"
                        } else if matches!(UiLanguage::current(cx), UiLanguage::Russian) {
                            "Передача + git.prepare"
                        } else {
                            "Handoff + git.prepare"
                        },
                    ),
                    window,
                    cx,
                ));
            }
        }
        {
            for git in [false, true] {
                if !self.can_start_fresh_chat(snapshot, git, cx) {
                    continue;
                }
                let label = tr("New ACP chat without loading history");
                let rights = if git {
                    "interactions + acp + git.prepare"
                } else {
                    "interactions + acp"
                };
                body = body
                    .child(Label::new(rights).size(LabelSize::Small))
                    .child(route.button(
                        Control::Collaborate(Click::NewChat(git)),
                        Button::new(("fresh-acp", route.stops.len()), label),
                        window,
                        cx,
                    ));
            }
        }
        body
    }
    pub(super) fn collaborate(
        &mut self,
        action: Click,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.try_collaborate(action, snapshot, window, cx).is_err() {
            if let Some(form) = &mut self.collaboration {
                form.failed = true;
                form.preview = None;
            } else {
                self.message = Some("Task action unavailable");
            }
        }
        cx.notify()
    }
    fn try_collaborate(
        &mut self,
        action: Click,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let endpoint = self
            .working_endpoint(cx)
            .context("Working profile required")?;
        let root = self
            .source
            .read(cx)
            .working_selection(cx)
            .context("No project")?
            .canonical_root;
        ensure!(
            root.to_str()
                .is_some_and(|path| agent_hub::client::agent_hub::matches_root(
                    &snapshot.project.canonical_root,
                    path
                )),
            "Project changed"
        );
        if let Click::NewChat(git) = action {
            ensure!(
                self.can_start_fresh_chat(snapshot, git, cx),
                "ACP unavailable"
            );
        }
        let new_chat = matches!(action, Click::NewChat(_));
        let action = match action {
            Click::NewChat(true) => Click::GitAccess(Feature::Chat),
            Click::NewChat(false) => Click::Access(Feature::Chat),
            other => other,
        };
        if let Click::Access(feature) | Click::GitAccess(feature) = action {
            ensure!(
                feature != Feature::Chat
                    || (self.chat_supported(matches!(action, Click::GitAccess(_)), cx)
                        && (!snapshot.restricted_execution
                            || self
                                .card(snapshot)
                                .is_some_and(|card| !card.archived && card.opinion_of.is_none()))),
                "ACP unavailable"
            );
            let language = UiLanguage::current(cx);
            let tr = |original: &'static str| language.translate(original);
            let id = if feature == Feature::Templates {
                String::new()
            } else {
                self.card(snapshot).context("No task")?.task_id.clone()
            };
            self.collaboration = Some(FormState {
                git: matches!(action, Click::GitAccess(_)),
                changed_chat: false,
                no_history: false,
                feature,
                valid: Arc::new(AtomicBool::new(true)),
                session: None,
                id,
                data: Data::default(),
                fields: [
                    field("ID", 1, window, cx),
                    field(tr("Title"), 1, window, cx),
                    field(tr("Instructions"), 5, window, cx),
                    field(tr("Model"), 1, window, cx),
                ],
                agent: String::new(),
                mode: "workspace".into(),
                reviewer: String::new(),
                verify: false,
                opinion: snapshot.restricted_execution,
                runs: Vec::new(),
                fragment: None,
                preview: None,
                values: Default::default(),
                deleting: None,
                failed: false,
                conflict: false,
                needs_grant: false,
                revision: 0,
                original: String::new(),
                options: TaskOptions {
                    mode: None,
                    model: None,
                    effort: None,
                },
            });
        }
        if action == Click::FinishManual {
            let form = self
                .collaboration
                .as_mut()
                .context("Missing template form")?;
            form.session
                .as_mut()
                .context("Access required")?
                .finish_manual_template_review()?;
        }
        if matches!(action, Click::Back | Click::FinishManual) {
            if let Some(form) = self.collaboration.take() {
                form.valid.store(false, Ordering::Release);
                if form.feature == Feature::Handoff
                    && let Some(Output::Saved(target)) = form.preview
                    && let Some((id, old)) = &self.selected
                    && id == &form.id
                    && let Some(source) = snapshot.view.tasks.iter().find(|row| row.task_id == *id)
                    && self.clean_chat_form(source, *old, cx)
                {
                    if let Some(card) = snapshot.view.tasks.iter().find(|row| {
                        row.task_id == target
                            && !row.archived
                            && (target != form.id || row.revision.0 > old.0)
                    }) {
                        self.open(Some(card), snapshot, window, cx);
                    } else {
                        self.editing = false;
                        self.selected = None;
                    }
                }
            }
            return Ok(());
        }
        let selection = if action == Click::Include {
            self.selection_fragment(snapshot, cx).ok()
        } else {
            None
        };
        if matches!(action, Click::Preview | Click::Confirm)
            && let Some(source) = self
                .collaboration
                .as_ref()
                .and_then(|form| form.fragment.as_ref())
        {
            ensure!(self.source_current(snapshot, source, cx), "Source changed");
        }
        let form = self.collaboration.as_mut().context("No form")?;
        let regrant = action == Click::Regrant;
        ensure!(
            !form.needs_grant || matches!(action, Click::Regrant | Click::Recover),
            "New grant required"
        );
        if regrant {
            ensure!(
                form.needs_grant
                    && form
                        .session
                        .as_ref()
                        .is_some_and(|session| session.unresolved().is_none()),
                "No renewable grant"
            );
        }
        let feature = form.feature;
        let id = form.id.clone();
        if !matches!(action, Click::Confirm | Click::Delete | Click::Field(_)) {
            form.invalidate();
        }
        let job = match action {
            Click::Access(_) | Click::GitAccess(_) | Click::Refresh | Click::Regrant => {
                Job::Load(new_chat)
            }
            Click::FreshChat if form.changed_chat && feature == Feature::Chat => Job::Load(true),
            Click::Agent(agent) => {
                form.agent = agent;
                return Ok(());
            }
            Click::Reviewer(agent) => {
                form.reviewer = agent;
                return Ok(());
            }
            Click::Mode(mode) => {
                form.mode = mode;
                return Ok(());
            }
            Click::Verification => {
                form.verify = !form.verify;
                return Ok(());
            }
            Click::Opinion(value) => {
                form.opinion = value;
                return Ok(());
            }
            Click::Run(run) => {
                if form.runs.contains(&run) {
                    form.runs.retain(|known| *known != run)
                } else {
                    form.runs.push(run)
                }
                return Ok(());
            }
            Click::Include => {
                form.fragment = if form.fragment.is_some() {
                    None
                } else {
                    Some(selection.context("No selection")?)
                };
                return Ok(());
            }
            Click::Adopt(index) => {
                let key = form.fields[0].read(cx).text(cx);
                let version = form.data.catalog.get(index).context("Missing version")?;
                ensure!(
                    version.template_id == key && !version.builtin,
                    "Template changed"
                );
                form.original = key;
                form.revision = version.revision.0;
                form.conflict = false;
                return Ok(());
            }
            Click::Edit(index) => {
                form.conflict = false;
                let version = form.data.catalog.get(index).context("Missing version")?;
                let template = version.template.as_ref().context("Missing template")?;
                form.original = version.template_id.clone();
                form.revision = version.revision.0;
                form.options = template.options.clone();
                form.agent = template.backend.clone();
                form.reviewer = template.reviewer.clone().unwrap_or_default();
                form.mode = template.git_mode.clone();
                form.verify = template.verification;
                for (editor, value) in form.fields.iter().zip([
                    if version.builtin {
                        format!("{}-copy", version.template_id)
                    } else {
                        version.template_id.clone()
                    },
                    template.title.clone(),
                    template.instruction.clone(),
                    template.options.model.clone().unwrap_or_default(),
                ]) {
                    editor.update(cx, |editor, cx| editor.set_text(value, window, cx));
                }
                return Ok(());
            }
            Click::Remove(index) => {
                form.deleting = form.data.catalog.get(index).cloned();
                return Ok(());
            }
            Click::Delete => Job::Delete(form.deleting.take().context("No deletion")?),
            Click::Preview if form.data.parent.is_some() => {
                form.values = form.texts(cx);
                ensure!(
                    form.data
                        .actions
                        .iter()
                        .any(|action| action == "opinion.preview"),
                    "Opinion unavailable"
                );
                Job::PreviewOpinion(form.data.revision)
            }
            Click::Preview => {
                form.values = form.texts(cx);
                let [key, title, text, model] = form.values.clone();
                let options = TaskOptions {
                    model: (!model.is_empty()).then_some(model),
                    ..form.options.clone()
                };
                if feature == Feature::Templates {
                    let revision = if key == form.original {
                        form.revision
                    } else {
                        0
                    };
                    Job::Template(
                        api::Template {
                            template_id: key,
                            title,
                            instruction: text,
                            backend: form.agent.clone(),
                            git_mode: form.mode.clone(),
                            options,
                            verification: form.verify,
                            reviewer: (!form.reviewer.is_empty()).then(|| form.reviewer.clone()),
                        },
                        revision,
                    )
                } else {
                    Job::Preview(Selection {
                        task_id: id.clone(),
                        revision: form.data.revision,
                        rules_revision: form.data.rules,
                        opinion: form.opinion,
                        backend: form.agent.clone(),
                        options,
                        summary: text,
                        runs: form.runs.clone(),
                        sources: form
                            .fragment
                            .iter()
                            .map(|source| source.source.clone())
                            .collect(),
                    })
                }
            }
            Click::Confirm => {
                ensure!(form.values == form.texts(cx), "Draft changed");
                match form.preview.take() {
                    Some(Output::Opinion(plan)) => Job::StartOpinion(plan.preview_id),
                    Some(Output::Plan(plan)) => Job::Confirm(plan.preview_id),
                    Some(Output::Template(plan)) => Job::Save(plan),
                    _ => anyhow::bail!("No preview"),
                }
            }
            Click::Recover => Job::Recover,
            _ => return Ok(()),
        };
        let git = form.git;
        let mut session = form.session.take();
        if action == Click::FreshChat {
            session = None;
        }
        let receipts = self.source.read(cx).collaboration_receipts.clone();
        let valid = form.valid.clone();
        let resume = if let Some(chat) = self.chats.get(&id) {
            chat.bookmark()?
        } else {
            self.bookmarks.borrow().get(&id).cloned()
        };
        let language = UiLanguage::current(cx);
        self.busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let (session, result) = cx
                .background_spawn(async move {
                    let result = (|| {
                        if session.is_none() {
                            let mut fresh = Session::open(endpoint, &root, valid, feature, git)?;
                            fresh.attach_receipts(receipts, &id)?;
                            session = Some(fresh);
                        } else if regrant || matches!(job, Job::Recover) {
                            session
                                .as_mut()
                                .context("Missing session")?
                                .reconnect(&root, valid)?;
                        }
                        if feature == Feature::Chat
                            && let Job::Load(fresh) = job
                        {
                            let mut chat = session
                                .take()
                                .context("Missing session")?
                                .chat(&id, resume, fresh)?;
                            chat.language = language;
                            let session_id = chat.resume_session();
                            return Ok(Output::Chat(Arc::new(chat), session_id));
                        }
                        job.execute(session.as_mut().context("Missing session")?, feature, &id)
                    })();
                    (session, result)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if this.snapshot(cx).is_none() {
                    this.close_extensions();
                    return;
                }
                let Some(form) = &mut this.collaboration else {
                    return;
                };
                form.session = session;
                form.failed = result.is_err();
                form.changed_chat = result.as_ref().is_err_and(|error| {
                    error.is::<agent_hub::client::collaboration::ChangedChat>()
                });
                form.no_history = result.as_ref().is_err_and(|error| {
                    error.is::<agent_hub::client::collaboration::HistoryUnavailable>()
                });
                if result.is_ok() {
                    form.needs_grant = false;
                    form.conflict = false;
                }
                match result {
                    Ok(Output::Chat(chat, resume)) => {
                        if let Some(previous) =
                            this.chats.insert(chat.task_id().into(), chat.clone())
                        {
                            previous.revoke();
                        }
                        this.collaboration = None;
                        window.dispatch_action(Box::new(OpenChat { chat, resume }), cx);
                    }
                    Ok(Output::Loaded(data)) => {
                        if data.exhausted != form.data.exhausted
                            || !data.agents.contains(&form.agent)
                        {
                            form.agent.clear();
                        }
                        form.data = data;
                    }
                    Ok(Output::Saved(target)) => {
                        if form.feature == Feature::Handoff
                            && form.data.parent.is_none()
                            && target == form.id
                        {
                            if let Some(previous) = this.chats.remove(&target) {
                                previous.revoke();
                            }
                            this.bookmarks.borrow_mut().remove(&target);
                        }
                        form.preview = Some(Output::Saved(target));
                    }
                    Ok(output) => form.preview = Some(output),
                    Err(error) => {
                        form.conflict =
                            error.is::<agent_hub::client::collaboration::TemplateChanged>();
                        if agent_hub::client::git_preview::needs_access(&error) {
                            form.data = Data::default();
                            form.deleting = None;
                            form.needs_grant = true;
                        }
                        form.preview = None;
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        Ok(())
    }
}
impl Board {
    pub(super) fn render_collaboration(
        &self,
        route: &mut Route<Control>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut body = v_flex().flex_none().gap_2();
        let language = UiLanguage::current(cx);
        let tr = |original: &'static str| language.translate(original);

        let Some(form) = &self.collaboration else {
            return body;
        };
        macro_rules! button {
            ($action:expr,$text:expr,$selected:expr) => {{
                let id = ("hub-extension", route.stops.len());
                body = body.child(route.button(
                    Control::Collaborate($action),
                    Button::new(id, $text).toggle_state($selected),
                    window,
                    cx,
                ));
            }};
        }
        if self.busy {
            return body.child(Label::new(tr(if self.source.read(cx).project.read(cx).is_remote(){"Waiting for the remote Hub. Check the trusted SSH terminal for pending requests."}else{"Waiting for Hub · check Desktop"})));
        }
        if form.failed && form.session.is_none() {
            body = body.child(
                Label::new(tr(if self.source.read(cx).project.read(cx).is_remote() {
                    "Check the remote Hub version and permissions in the trusted SSH terminal."
                } else {
                    "Requires Hub IPC 1.7 and explicit access in Desktop."
                }))
                .color(Color::Warning),
            );
        } else if form.needs_grant {
            body = body.child(
                Label::new(tr(
                    "Access expired. Draft retained. Preview again after granting access.",
                ))
                .color(Color::Warning),
            );
        } else if form.conflict {
            body = body.child(
                Label::new(tr("Template changed. Refresh and compare with your draft."))
                    .color(Color::Warning),
            );
        } else if form.failed {
            body = body.child(
                Label::new(tr(
                    "Unavailable or changed. Check access, rules and revision. Draft retained.",
                ))
                .color(Color::Warning),
            );
        }
        if let Some(operation) = form.session.as_ref().and_then(Session::unresolved) {
            body = body.child(Label::new(operation.to_string()));
            if form.session.as_ref().is_some_and(Session::can_read_receipt) {
                button!(Click::Recover, tr("Grant access and reconcile"), false);
            } else {
                body = body.child(Label::new(tr("Receipt lookup unavailable. Compare the template catalog manually. Do not repeat the write.")));
                button!(
                    Click::FinishManual,
                    UiLanguage::label(cx, "Finish manual review"),
                    false
                );
                for version in &form.data.catalog {
                    if let Some(template) = &version.template {
                        body = body.child(Label::new(format!(
                            "{} · {} · {}",
                            version.template_id, version.revision.0, template.instruction
                        )));
                    }
                }
            }
            button!(Click::Back, tr("Back to task"), false);
            return body;
        }
        button!(Click::Back, tr("Back to task"), false);
        if let Some(Output::Saved(id)) = &form.preview
            && form.data.parent.is_none()
        {
            return body.child(Label::new(format!("✓ {id}")));
        }
        if form.feature == Feature::Chat && form.changed_chat {
            button!(
                Click::FreshChat,
                tr("Attempt changed. Request access for a new chat"),
                false
            );
            return body;
        }
        if form.feature == Feature::Chat && form.no_history {
            return body.child(Label::new(tr(
                "Update Agent Hub to load completed chat history.",
            )));
        }
        if form.feature == Feature::Chat {
            return body.child(Label::new(tr(
                "After restarting Ferron, use the task panel to answer or stop a running turn.",
            )));
        }
        if form.session.is_none() {
            return body;
        }
        if form.needs_grant {
            button!(Click::Regrant, tr("Request access again"), false);
            return body;
        }
        if let Some(parent) = &form.data.parent {
            let ru = matches!(language, UiLanguage::Russian);
            let name = if ru {
                "Второе мнение для задачи"
            } else {
                "Second opinion for task"
            };
            body = body.child(Label::new(format!("#{} · {name} #{parent}", form.id)));
            button!(
                Click::Refresh,
                if ru {
                    "Обновить результат"
                } else {
                    "Refresh result"
                },
                false
            );
            if let Some(result) = &form.data.result {
                body = body.child(div().text_sm().child(result.clone()));
            } else if let Some(Output::Opinion(plan)) = &form.preview {
                body = body
                    .child(Label::new(super::creation_rules_label(
                        plan.rules_revision.0,
                        "",
                        ru,
                    )))
                    .child(
                        div()
                            .text_sm()
                            .child(agent_hub::client::acp::describe_execution(
                                &plan.execution,
                                tr,
                            )),
                    )
                    .child(div().text_sm().child(if ru {
                        "Только временная папка. Нет доступа к проекту, сети и проверкам проекта."
                    } else {
                        "Temporary folder only. No project access, network or project checks."
                    }));
                for limitation in &plan.limitations {
                    body = body.child(div().text_sm().child(limitation.clone()));
                }
                body = body.child(
                    div()
                        .text_sm()
                        .child(format!("SHA-256 · {}\n{}", plan.prompt_sha256, plan.prompt)),
                );
                button!(
                    Click::Confirm,
                    if ru {
                        "Подтвердить изолированный запуск"
                    } else {
                        "Confirm isolated run"
                    },
                    false
                );
            } else if !matches!(form.preview, Some(Output::Saved(_)))
                && form
                    .data
                    .actions
                    .iter()
                    .any(|name| name == "opinion.preview")
            {
                button!(
                    Click::Preview,
                    if ru {
                        "Просмотреть запуск второго мнения"
                    } else {
                        "Preview second opinion run"
                    },
                    false
                );
            } else {
                body = body.child(Label::new(if ru {
                    "Результат пока недоступен. Проверьте состояние задачи."
                } else {
                    "Result unavailable. Check task status."
                }));
            }
            return body;
        }
        button!(Click::Refresh, tr("Refresh without replacing draft"), false);
        if let Some(version) = &form.deleting {
            button!(
                Click::Delete,
                format!(
                    "{} {} · {}",
                    tr("Confirm deletion"),
                    version.template_id,
                    version.revision.0
                ),
                false
            );
            return body;
        }
        let templates = form.feature == Feature::Templates;
        if templates {
            let key = form.fields[0].read(cx).text(cx);
            for (index, version) in form.data.catalog.iter().enumerate() {
                if !version.builtin
                    && version.template_id == key
                    && version.revision.0
                        != if key == form.original {
                            form.revision
                        } else {
                            0
                        }
                {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        tr("Saved revision"),
                        version.revision.0
                    )));
                    if let Some(saved) = &version.template {
                        body = body.child(Label::new(saved_description(saved, language)));
                    } else {
                        body = body.child(Label::new(tr("Deleted")));
                    }
                    button!(
                        Click::Adopt(index),
                        tr("Keep draft on this revision"),
                        false
                    );
                }
                if let Some(template) = &version.template {
                    button!(
                        Click::Edit(index),
                        format!(
                            "{} · {} · {}",
                            if version.builtin {
                                match template.template_id.as_str() {
                                    "tests" => tr("Add regression tests"),
                                    "review" => tr("Review changes"),
                                    "architecture" => tr("Evaluate architecture"),
                                    "dependencies" => tr("Review dependency updates"),
                                    "performance" => tr("Investigate performance"),
                                    "documentation" => tr("Update documentation"),
                                    "ci" => tr("Review CI failures"),
                                    _ => &template.title,
                                }
                            } else {
                                &template.title
                            },
                            template.template_id,
                            version.revision.0
                        ),
                        form.original == template.template_id
                    );
                    if !version.builtin {
                        button!(
                            Click::Remove(index),
                            format!("{} {}", tr("Delete"), version.template_id),
                            false
                        );
                    }
                }
            }
        } else {
            body = body.child(Label::new(format!("#{} · {}", form.id, form.data.revision)));
            if let Some(backend) = &form.data.exhausted {
                body = body.child(
                    Label::new(format!(
                        "{backend} · {}",
                        if form.data.agents.is_empty()
                            || !form
                                .data
                                .actions
                                .iter()
                                .any(|action| action == "tasks.assign")
                        {
                            tr("Quota exhausted. No alternative available.")
                        } else {
                            tr("Quota exhausted. Choose another agent or refresh.")
                        }
                    ))
                    .color(Color::Warning),
                );
            }
            for (opinion, action, title) in [
                (false, "tasks.assign", tr("Switch agent")),
                (
                    true,
                    "tasks.second_opinion",
                    tr("Second opinion · isolated folder, no project checks"),
                ),
            ] {
                if form.data.actions.iter().any(|name| name == action) {
                    button!(Click::Opinion(opinion), title, form.opinion == opinion);
                }
            }
            for run in &form.data.runs {
                button!(
                    Click::Run(*run),
                    format!("{} {run}", tr("Attempt")),
                    form.runs.contains(run)
                );
            }
            button!(
                Click::Include,
                tr("Include editor selection"),
                form.fragment.is_some()
            );
            if let Some(fragment) = &form.fragment {
                body = body
                    .child(Label::new(fragment.location()))
                    .child(Label::new(fragment.source.text.clone()));
            }
        }
        for (index, editor) in form.fields.iter().enumerate() {
            if !templates && index < 2 {
                continue;
            }
            body = body
                .child(Label::new(match index {
                    0 => "ID",
                    1 => tr("Title"),
                    2 => tr("Instructions / summary"),
                    _ => tr("Model · blank inherits"),
                }))
                .child(route.editor(
                    Control::Collaborate(Click::Field(index)),
                    editor,
                    window,
                    cx,
                ));
        }
        for agent in &form.data.agents {
            button!(
                Click::Agent(agent.clone()),
                agent.clone(),
                form.agent == *agent
            );
        }
        if templates {
            for mode in ["workspace", "shared", "isolated"] {
                button!(Click::Mode(mode.into()), mode, form.mode == mode);
            }
            button!(
                Click::Verification,
                tr("Require a configured check"),
                form.verify
            );
            button!(
                Click::Reviewer(String::new()),
                tr("No reviewer"),
                form.reviewer.is_empty()
            );
            for agent in &form.data.agents {
                button!(
                    Click::Reviewer(agent.clone()),
                    format!("{} · {agent}", tr("Reviewer")),
                    form.reviewer == *agent
                );
            }
        }
        if form.data.agents.contains(&form.agent)
            && (templates
                || form.data.actions.iter().any(|name| {
                    name == if form.opinion {
                        "tasks.second_opinion"
                    } else {
                        "tasks.assign"
                    }
                }))
        {
            button!(Click::Preview, tr("Send for preview"), false);
        }
        if form.values == form.texts(cx) {
            let result = match &form.preview {
                Some(Output::Template(plan)) => Some((&plan.execution, &plan.prompt, true)),
                Some(Output::Plan(plan)) => {
                    for limit in &plan.limitations {
                        body = body.child(Label::new(limit.clone()).color(Color::Warning));
                    }
                    Some((
                        &plan.execution,
                        &plan.prompt,
                        !plan.allowed_actions.is_empty(),
                    ))
                }
                _ => None,
            };
            if let Some((execution, prompt, enabled)) = result {
                body = body
                    .child(Label::new(agent_hub::client::acp::describe_execution(
                        execution, tr,
                    )))
                    .child(Label::new(prompt.clone()));
                if enabled {
                    button!(
                        Click::Confirm,
                        if templates {
                            tr("Save template")
                        } else if form.opinion {
                            tr("Create linked task")
                        } else {
                            tr("Confirm switch")
                        },
                        false
                    );
                }
            }
        }
        body
    }
}

fn saved_description(saved: &api::Template, language: UiLanguage) -> String {
    let tr = |original: &'static str| language.translate(original);
    let inherited = tr("Project default");
    let policy = match saved.git_mode.as_str() {
        "workspace" => tr("Workspace"),
        "shared" => tr("Shared checkout"),
        "isolated" => tr("Isolated checkout"),
        other => other,
    };
    let verification = if saved.verification {
        tr("Approved command required")
    } else {
        tr("Follow project rules")
    };
    [
        (tr("Title"), saved.title.as_str()),
        (tr("Agent"), saved.backend.as_str()),
        (tr("Checkout"), policy),
        (
            tr("Model"),
            saved.options.model.as_deref().unwrap_or(inherited),
        ),
        (
            tr("Mode"),
            saved.options.mode.as_deref().unwrap_or(inherited),
        ),
        (
            tr("Effort"),
            saved.options.effort.as_deref().unwrap_or(inherited),
        ),
        (tr("Verification"), verification),
        (
            tr("Reviewer"),
            saved.reviewer.as_deref().unwrap_or(tr("None selected")),
        ),
        (tr("Instructions"), saved.instruction.as_str()),
    ]
    .into_iter()
    .map(|(name, value)| format!("{name} · {value}"))
    .collect::<Vec<_>>()
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_template_uses_localized_settings_and_verbatim_instructions() {
        let mut saved = api::Template {
            template_id: "local".into(),
            title: "Test".into(),
            backend: "qwen".into(),
            options: TaskOptions {
                mode: None,
                model: Some("exact-model".into()),
                effort: None,
            },
            git_mode: "isolated".into(),
            instruction: "python3 -B проверка.py".into(),
            verification: false,
            reviewer: None,
        };
        for (language, expected, required) in [
            (
                UiLanguage::Russian,
                "По правилам проекта",
                "Нужна одобренная команда",
            ),
            (
                UiLanguage::English,
                "Follow project rules",
                "Approved command required",
            ),
        ] {
            saved.verification = false;
            let shown = saved_description(&saved, language);
            assert!(
                shown.contains(expected)
                    && shown.contains("exact-model")
                    && shown.ends_with(&saved.instruction)
            );
            assert!(!shown.contains("TaskOptions") && !shown.contains("false"));
            saved.verification = true;
            assert!(saved_description(&saved, language).contains(required));
        }
    }
}
