use super::*;
use agent_hub::client::connection::Endpoint;
#[cfg(feature = "git-context-test")]
use agent_hub::client::review::Stage;
use agent_hub::client::review::{ReadOnlyResult, ReviewIssue, RunState, readable};
use agent_hub::review::transfer::{RegisteredCopy, Transfer, supported_modes};
use agent_hub::{
    client::review::{Confirmation, Pending, ResultView, Session, State, changed_lines, wire},
    memory::Directory,
    policy::Access,
};
use anyhow::{Context as _, Result, ensure};
use gpui::Subscription;
use project::{
    Project, ProjectPath,
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use util::ResultExt;
use util::rel_path::RelPath;

actions!(agent_hub, [OpenReview]);

pub(super) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(open_review);
    })
    .detach();
}

fn open_review(
    workspace: &mut Workspace,
    _: &OpenReview,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let source = crate::subscription::panel(cx.entity(), workspace, cx);
    #[cfg(feature = "git-context-test")]
    let fixture_home = std::env::var_os("FERRON_TEST_REVIEW_HOME").map(PathBuf::from);
    let selected = || {
        #[cfg(feature = "git-context-test")]
        if let Some(home) = &fixture_home {
            return Some((
                Endpoint::isolated("review", home).log_err()?,
                home.join("A/магазин"),
            ));
        }
        let panel = source.read(cx);
        let selection = panel.working_selection(cx)?;
        Some((
            panel.endpoint(&selection, cx).log_err()?,
            selection.canonical_root,
        ))
    };
    let Some((endpoint, root)) = selected() else {
        window.dispatch_action(Box::new(crate::ConnectProject), cx);
        return;
    };
    let project = workspace.project().clone();
    let owner = cx.weak_entity();
    if endpoint.is_remote() != project.read(cx).is_remote()
        || (!endpoint.is_remote() && !permitted(&project, &root, cx))
    {
        return;
    }
    let directory = if endpoint.is_remote() {
        None
    } else {
        let Ok(directory) = Directory::capture(&root) else {
            return;
        };
        Some(directory)
    };
    let item = cx.new(|cx| {
        let store = project.read(cx).worktree_store().downgrade();
        let subscription = TrustedWorktrees::try_get_global(cx).map(|trust| {
            cx.subscribe(&trust, move |this: &mut Live, _, event, cx| {
                if matches!(event, TrustedWorktreesEvent::Restricted(target, _) if target == &store)
                {
                    this.valid.store(false, Ordering::Release);
                    this.clear_projection();
                    this.plan = None;
                    this.transfer = None;
                    cx.notify();
                }
            })
        });
        let settings_guard = cx.observe_global::<settings::SettingsStore>(|this: &mut Live, cx| {
            if !this.permitted(cx) {
                this.valid.store(false, Ordering::Release);
                this.clear_projection();
                cx.notify();
            }
        });
        Live {
            _settings_guard: settings_guard,
            focus: cx.focus_handle(),
            owner,
            mismatch: None,
            symbol_line: None,
            project,
            endpoint,
            subscription: source
                .read(cx)
                .current(cx)
                .ok()
                .map(|snapshot| snapshot.session_id),
            source,
            #[cfg(feature = "git-context-test")]
            fixture_home,
            root,
            directory,
            copy: None,
            _subscription: subscription,
            valid: Arc::new(AtomicBool::new(true)),
            session: None,
            runs: Vec::new(),
            summary: None,
            saved: BTreeMap::new(),
            selected: None,
            compare: None,
            page: 0,
            all: false,
            busy: false,
            message: "",
            #[cfg(feature = "git-context-test")]
            stage: None,
            detail: String::new(),
            #[cfg(feature = "git-context-test")]
            sample: String::new(),
            fingerprints: BTreeMap::new(),
            sent_key: None,
            drafts: BTreeMap::new(),
            plan: None,
            pending: None,
            sent: Vec::new(),
            artifact: None,
            transfer: None,
            selected_blocks: Vec::new(),
        }
    });
    workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
}
fn permitted(project: &Entity<Project>, root: &Path, cx: &App) -> bool {
    let project = project.read(cx);
    project.visible_worktrees(cx).any(|tree| {
        let tree = tree.read(cx);
        tree.abs_path().as_ref() == root
            && Access::project_permitted(
                project,
                &ProjectPath {
                    worktree_id: tree.id(),
                    path: RelPath::empty_arc(),
                },
                cx,
            )
    })
}
type Run = (String, u32);
struct Live {
    focus: FocusHandle,
    owner: gpui::WeakEntity<Workspace>,
    mismatch: Option<wire::Comment>,
    symbol_line: Option<usize>,
    project: Entity<Project>,
    subscription: Option<uuid::Uuid>,
    endpoint: Endpoint,
    source: Entity<crate::subscription::Subscription>,
    #[cfg(feature = "git-context-test")]
    fixture_home: Option<PathBuf>,
    root: PathBuf,
    directory: Option<Directory>,
    copy: Option<RegisteredCopy>,
    _subscription: Option<Subscription>,
    _settings_guard: Subscription,
    valid: Arc<AtomicBool>,
    session: Option<Session>,
    runs: Vec<Run>,
    summary: Option<Arc<ReadOnlyResult>>,
    saved: BTreeMap<Run, Arc<ResultView>>,
    selected: Option<Run>,
    compare: Option<Run>,
    page: usize,
    all: bool,
    busy: bool,
    message: &'static str,
    #[cfg(feature = "git-context-test")]
    stage: Option<Stage>,
    detail: String,
    #[cfg(feature = "git-context-test")]
    sample: String,
    fingerprints: BTreeMap<(String, u32, String), [u8; 32]>,
    sent_key: Option<(String, u32, String)>,
    drafts: BTreeMap<(String, u32, String), Vec<(wire::Comment, Entity<Editor>)>>,
    plan: Option<(Confirmation, Vec<wire::Comment>)>,
    pending: Option<Pending>,
    sent: Vec<wire::Comment>,
    artifact: Option<String>,
    transfer: Option<Transfer>,
    selected_blocks: Vec<usize>,
}
impl Drop for Live {
    fn drop(&mut self) {
        self.valid.store(false, Ordering::Release)
    }
}
impl EventEmitter<ItemEvent> for Live {}
impl Focusable for Live {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Item for Live {
    type Event = ItemEvent;
    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        UiLanguage::label(cx, "Saved result").into()
    }
    fn show_toolbar(&self) -> bool {
        false
    }
}
#[derive(Clone)]
enum Action {
    Revoke,
    #[cfg(feature = "git-context-test")]
    Stage(Stage),
    Grant,
    Load(Run),
    Recheck(Arc<ReadOnlyResult>),
    Attachment(Arc<ReadOnlyResult>, usize),
    File(usize),
    Preview,
    Rework,
    Accept,
    Lookup,
}
enum Response {
    #[cfg(feature = "git-context-test")]
    Stage(Option<Stage>, String),
    Connected,
    Summary(Arc<ReadOnlyResult>),
    Attachment(Arc<ReadOnlyResult>, String),
    Loaded(Arc<ResultView>, Option<RegisteredCopy>),
    File(String),
    Plan(Confirmation),
    Confirmed,
}
impl Live {
    fn directory_matches(&self) -> bool {
        self.directory.as_ref().map_or_else(
            || self.endpoint.is_remote(),
            |directory| directory.matches(&self.root),
        )
    }

    fn permitted(&self, cx: &App) -> bool {
        self.endpoint.is_remote() == self.project.read(cx).is_remote()
            && (self.endpoint.is_remote() || permitted(&self.project, &self.root, cx))
            && (!self.endpoint.is_working()
                || self
                    .source
                    .read(cx)
                    .working_selection(cx)
                    .is_some_and(|selection| selection.canonical_root == self.root)
                    && self
                        .source
                        .read(cx)
                        .current(cx)
                        .is_ok_and(|snapshot| Some(snapshot.session_id) == self.subscription))
    }
    fn clear_projection(&mut self) {
        #[cfg(feature = "git-context-test")]
        {
            self.stage = None;
            self.sample.clear();
        }
        self.summary = None;
        self.detail.clear();
        self.session = None;
        self.selected = None;
        self.saved.clear();
        self.runs.clear();
        self.compare = None;
        self.copy = None;
        self.artifact = None;
        self.symbol_line = None;
        self.mismatch = None;
        self.plan = None;
        self.transfer = None;
        self.selected_blocks.clear();
    }
    fn current(&self) -> Option<&Arc<ResultView>> {
        self.saved.get(self.selected.as_ref()?)
    }
    fn comments(&self, cx: &App) -> Vec<wire::Comment> {
        self.current()
            .and_then(|view| self.drafts.get(&view.key()))
            .into_iter()
            .flatten()
            .filter_map(|(note, editor)| {
                let text = editor.read(cx).text(cx);
                (!text.trim().is_empty()).then(|| wire::Comment {
                    text,
                    ..note.clone()
                })
            })
            .collect()
    }
    fn show_summary(&mut self, summary: Arc<ReadOnlyResult>, cx: &mut Context<Self>) {
        let displayed = Arc::downgrade(&summary);
        self.summary = Some(summary);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            if let Some(summary) = displayed.upgrade() {
                this.update(cx, |this, cx| {
                    if this
                        .summary
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &summary))
                    {
                        if !this.permitted(cx) || !this.directory_matches() {
                            this.clear_projection();
                            cx.notify();
                        } else {
                            this.dispatch(Action::Recheck(summary), cx);
                        }
                    }
                })
                .log_err();
            }
        })
        .detach();
    }

    fn dispatch(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.busy || !self.directory_matches() || !self.permitted(cx) {
            return;
        }
        if self.pending.is_some()
            && !matches!(
                action,
                Action::Lookup | Action::Grant | Action::Load(_) | Action::Revoke
            )
        {
            return;
        }
        if let Action::Attachment(displayed, _) = &action
            && !self
                .summary
                .as_ref()
                .is_some_and(|summary| Arc::ptr_eq(displayed, summary))
        {
            return;
        }
        if !matches!(action, Action::Recheck(_)) {
            self.artifact = None;
        }
        self.transfer = None;
        self.selected_blocks.clear();
        #[cfg(feature = "git-context-test")]
        let mut sample = String::new();
        #[cfg(feature = "git-context-test")]
        if let Action::Stage(stage) = action {
            if stage == Stage::Repeat && self.copy_path().is_none() {
                return;
            }
            if matches!(stage, Stage::Test | Stage::Preview | Stage::Start) {
                sample = self
                    .project
                    .read(cx)
                    .opened_buffers(cx)
                    .iter()
                    .find_map(|buffer| {
                        let buffer = buffer.read(cx);
                        (buffer.is_dirty()
                            && buffer.file()?.file_system_abs_path(cx)?
                                == self.root.join("sample.txt"))
                        .then(|| buffer.text())
                    })
                    .unwrap_or_default();
                if !crate::context::safe_text(&sample)
                    || sample.len() > 8192
                    || stage != Stage::Test && sample != self.sample
                {
                    self.stage = Some(Stage::Test);
                    self.detail.clear();
                    self.message = "Review changed. Preview again.";
                    cx.notify();
                    return;
                }
                self.sample = sample.clone();
            }
        }
        let comments = self.comments(cx);
        if matches!(action, Action::Preview) && comments.is_empty() {
            self.message = "Add comment";
            cx.notify();
            return;
        }
        let mut confirmation = None;
        if matches!(action, Action::Rework) {
            let Some((accepted, original)) = self.plan.take() else {
                return;
            };
            if original != comments {
                self.message = "Review changed. Preview again.";
                cx.notify();
                return;
            }
            confirmation = Some(accepted);
            self.sent_key = self.current().map(|view| view.key());
            self.sent = comments.clone();
        }
        if matches!(action, Action::Accept) {
            self.sent.clear()
        }
        if matches!(action, Action::Preview) {
            self.sent = comments.clone()
        }
        if !matches!(action, Action::Recheck(_)) {
            self.summary = None;
        }
        self.plan = None;
        let mut session = self.session.take();
        let mut pending = self.pending.clone();
        let endpoint = self.endpoint.clone();
        #[cfg(feature = "git-context-test")]
        let fixture_home = self.fixture_home.clone();
        let root = self.root.clone();
        if matches!(action, Action::Revoke) {
            self.clear_projection();
        }
        if matches!(action, Action::Grant) {
            self.clear_projection();
            self.valid = Arc::new(AtomicBool::new(true));
        }
        let valid = self.valid.clone();
        #[cfg(feature = "git-context-test")]
        let registration = self.copy.clone();
        let current = self.current().cloned();
        self.busy = true;
        self.message = "Waiting for Hub";
        let job = cx.background_spawn(async move {
            let result = (|| -> Result<Response> {
                if matches!(action, Action::Grant) {
                    #[cfg(feature = "git-context-test")]
                    if let Some(home) = fixture_home {
                        session = Some(Session::connect(&home, &root, valid)?);
                        return Ok(Response::Connected);
                    }
                    session = Some(Session::open(endpoint.clone(), &root, valid)?);
                    return Ok(Response::Connected);
                }
                let client = session.as_mut().context("Review access required")?;
                if matches!(action, Action::Revoke) {
                    client.revoke()?;
                    return Ok(Response::Connected);
                }
                #[cfg(feature = "git-context-test")]
                if let Action::Stage(stage) = action {
                    let (next, details) =
                        client.stage(stage, sample, current.as_deref(), registration.as_ref())?;
                    return Ok(Response::Stage(next, details));
                }
                if let Action::Attachment(summary, index) = action {
                    let text = client.snapshot_attachment(&summary, index)?;
                    return Ok(Response::Attachment(summary, text));
                }
                if let Action::Recheck(summary) = action {
                    client.recheck_summary(&summary)?;
                    return Ok(Response::Summary(summary));
                }
                if let Action::Load(run) = action {
                    if client.summary_only() {
                        return Ok(Response::Summary(Arc::new(
                            client.load_summary(&run.0, run.1)?,
                        )));
                    }
                    let view = Arc::new(client.load(&run.0, run.1)?);
                    let registration = (|| {
                        if endpoint.is_remote() {
                            return None;
                        }
                        let copy = Path::new(view.summary.actual_root.as_deref()?);
                        if endpoint.is_working()
                            && (!view.checkout_matches(copy)
                                || view.summary.repository_id.is_none())
                        {
                            return None;
                        }
                        if view.summary.mode == "workspace"
                            && copy == root
                            && view.summary.branch.is_none()
                            && view.summary.sha.is_none()
                        {
                            return RegisteredCopy::workspace(&root).ok();
                        }
                        if !matches!(
                            (view.summary.mode.as_str(), copy == root),
                            ("isolated", false) | ("shared", true)
                        ) {
                            return None;
                        }
                        let pin = RegisteredCopy::capture(&root, copy).ok()?;
                        futures::executor::block_on(agent_hub::review::transfer::verify_checkout(
                            &root,
                            copy,
                            view.summary.branch.as_deref()?,
                            view.summary.sha.as_deref()?,
                        ))
                        .ok()?;
                        pin.matches(&root, copy).then_some(pin)
                    })();
                    return Ok(Response::Loaded(view, registration));
                }
                if matches!(action, Action::Lookup) {
                    client.reconcile(pending.as_ref().context("Missing operation")?)?;
                    pending = None;
                    return Ok(Response::Confirmed);
                }
                let current = current.context("Missing snapshot")?;
                match action {
                    Action::File(index) => {
                        let bytes = client.artifact(&current, index)?;
                        let text =
                            String::from_utf8(bytes).map_err(|_| ReviewIssue::FileUnavailable)?;
                        ensure!(!text.contains('\0'), ReviewIssue::FileUnavailable);
                        Ok(Response::File(text))
                    }
                    Action::Preview => Ok(Response::Plan(client.preview(&current, comments)?)),
                    Action::Accept | Action::Rework => {
                        client.write(&current, confirmation, &mut pending)?;
                        client.refresh().log_err();
                        Ok(Response::Confirmed)
                    }
                    _ => anyhow::bail!("Unknown review action"),
                }
            })();
            (session, pending, result)
        });
        cx.spawn(async move |this, cx| {
            let (session, pending, result) = job.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.pending = pending;
                if !this.valid.load(Ordering::Acquire)
                    || !this.directory_matches()
                    || !this.permitted(cx)
                {
                    this.clear_projection();
                    this.message = "Review access required";
                    cx.notify();
                    return;
                }
                if result.is_err() {
                    this.summary = None;
                }
                this.session = session;
                this.message = "";
                match result {
                    #[cfg(feature="git-context-test")]
Ok(Response::Stage(stage, text)) => {
                        this.stage = stage;
                        this.detail = text;
                    }
                    Ok(Response::Connected) => {
                        this.runs = this
                            .session
                            .as_ref()
                            .and_then(|session| session.runs().ok())
                            .unwrap_or_default();
                        #[cfg(feature="git-context-test")]
if this.runs.is_empty()
                            && this.fixture_home.as_ref().is_some_and(|home|home.join("review-stand").is_file())
                            && this.pending.is_none()
                        {
                            this.stage = Some(Stage::Inspect);
                        }
                    }
                    Ok(Response::Attachment(summary,text)) => {
                        this.artifact=Some(text);
                        this.show_summary(summary,cx);
                    }
                    Ok(Response::Summary(summary)) => this.show_summary(summary, cx),
                    Ok(Response::Loaded(view, registration)) => {
                        this.detail.clear();
                        #[cfg(feature="git-context-test")]
                        { this.stage = None; }
                        let key = (view.summary.task_id.clone(), view.summary.run.get());
                        if view.fingerprint().ok().is_none_or(|digest| {
                            *this.fingerprints.entry(view.key()).or_insert(digest) != digest
                        }) {
                            this.clear_projection();
                            this.message = "Review changed. Preview again.";
                        } else {
                            this.copy = registration;
                            this.selected = Some(key.clone());
                            this.saved.insert(key, view);
                            this.artifact = None;
                            this.mismatch = None;
                            this.page = 0;
                            this.compare = None;
                        }
                    }
                    Ok(Response::File(text)) => this.artifact = Some(text),
                    Ok(Response::Plan(plan)) => {
                        this.plan = Some((plan, this.sent.clone()));
                    }
                    Ok(Response::Confirmed) => {
                        if let Some(key) = this.sent_key.take() {
                            if let Some(inputs) = this.drafts.get_mut(&key) {
                                inputs.retain(|(note, editor)| {
                                    let text = editor.read(cx).text(cx);
                                    !this.sent.iter().any(|sent| {
                                        sent.path == note.path
                                            && sent.line == note.line
                                            && sent.side == note.side
                                            && sent.text == text
                                    })
                                });
                            }
                        }
                        this.sent.clear();
                        this.selected = None;
                        this.saved.clear();
                        this.artifact = None;
                        this.compare = None;
                        this.runs = this
                            .session
                            .as_ref()
                            .and_then(|client| client.runs().ok())
                            .unwrap_or_default();
                        this.message = "Receipt confirmed";
                    }
                    Err(error) if error.is::<ReviewIssue>() => {
                        this.message = match error.downcast_ref::<ReviewIssue>() {
                            Some(ReviewIssue::FileUnavailable) => {
                                this.artifact = None;
                                "File unavailable"
                            }
                            Some(ReviewIssue::ReadAgain) => {
                                this.saved.clear();
                                this.artifact = None;
                                this.copy = None;
                                this.compare = None;
                                this.selected = None;
                                this.plan = None;
                                this.mismatch = None;
                                "Snapshot changed. Select the attempt again."
                            }
                            Some(ReviewIssue::UnknownOutcome) => {
                                "Outcome unknown. Check the receipt again or inspect the history."
                            }
                            Some(ReviewIssue::CommentLimit) => {
                                "Shorten comments. The JSON array including fields and escapes is limited to 16,384 UTF-8 bytes."
                            }
                            _ => "Check the selected lines and enter up to 32 comments.",
                        };
                    }
                    Err(error) => {
                        log::warn!("Review: {error}");
                        this.clear_projection();
                        this.message = if this.pending.is_some() {
                            "Request review access again, then check the receipt."
                        } else {
                            "Review unavailable. Request access again."
                        };
                    }
                }
                cx.notify()
            })
        })
        .detach_and_log_err(cx);
        cx.notify()
    }
    fn button(&self, title: &'static str, action: Action, cx: &Context<Self>) -> Button {
        Button::new(title, UiLanguage::label(cx, title))
            .disabled(self.busy || self.session.is_none() && !matches!(action, Action::Grant))
            .on_click(cx.listener(move |this, _, _, cx| this.dispatch(action.clone(), cx)))
    }
}
impl Render for Live {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let label = move |key: &'static str| language.translate(key);
        let mut view = v_flex()
            .size_full()
            .id("live-review")
            .overflow_y_scroll()
            .track_focus(&self.focus)
            .gap_2()
            .p_4();
        if !self.permitted(cx) || !self.directory_matches() {
            return view.child(Label::new(label("Review access required")));
        }
        if self.endpoint.is_working() {
            view = view
                .child(Label::new(self.root.display().to_string()))
                .child(Label::new(
                    "tasks.read · tasks.write · git.prepare · review",
                )).child(Label::new(label("Review requires task write access. Reading a snapshot does not approve any changes.")));
        }
        view = view.child(
            h_flex()
                .gap_2()
                .child(self.button("Request review access", Action::Grant, cx))
                .child(Label::new(label(self.message)))
                .when(self.session.is_some(), |row| {
                    row.child(self.button("Revoke access", Action::Revoke, cx))
                }),
        );
        if let Some(pending) = &self.pending {
            view = view
                .child(self.button("Check receipt", Action::Lookup, cx))
                .child(
                    Button::new("finish-review", label("Finish manual review"))
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pending = None;
                            this.sent_key = None;
                            this.sent.clear();
                            this.message = "";
                            cx.notify();
                        })),
                );
            let (task, run) = pending.origin();
            view = view
                .child(Label::new(format!(
                    "{} · #{} · {} {} · {}",
                    self.root.display(),
                    task,
                    label("Attempt"),
                    run,
                    pending.operation
                )))
                .child(Label::new(label(
                    "Closing this tab discards comments and receipt tracking.",
                )));
        }
        #[cfg(feature = "git-context-test")]
        if let Some(stage) = self.stage {
            let title = match stage {
                Stage::Inspect => "Inspect isolated task #2",
                Stage::Prepare => "Confirm preparation",
                Stage::Test => "Run local test",
                Stage::Preview => "Send failure and unsaved sample for preview",
                Stage::Start => "Confirm test run",
                Stage::Repeat => "Repeat in task copy",
            };
            view = view.child(self.button(title, Action::Stage(stage), cx));
        }
        for line in self.detail.lines() {
            view = view.child(Label::new(line.to_string()));
        }
        for (index, run) in self.runs.iter().enumerate() {
            let run = run.clone();
            let step = self
                .saved
                .get(&run)
                .map(|view| format!(" · {} {}", label("Step"), view.summary.attempt.step))
                .unwrap_or_default();
            view = view.child(
                Button::new(
                    ("run", index),
                    format!("#{} · {} {}{}", run.0, label("Attempt"), run.1, step),
                )
                .disabled(self.busy)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.dispatch(Action::Load(run.clone()), cx)),
                ),
            );
        }
        if let Some(ReadOnlyResult::Workspace {
            task,
            run,
            operation,
            text,
        }) = self.summary.as_deref()
        {
            let title = if matches!(language, UiLanguage::Russian) {
                "Результат Workspace · Только чтение"
            } else {
                "Workspace result · Read only"
            };
            return view.child(
                div()
                    .text_sm()
                    .child(format!("{title}\n{task} #{run} · {}\n{text}", operation.0)),
            );
        }
        if let Some(ReadOnlyResult::Git(summary, details)) = self.summary.as_deref()
            && let Some(checkout) = &summary.checkout
        {
            let (title, branch, base) = if matches!(language, UiLanguage::Russian) {
                ("Сводка снимка · Только чтение", "Ветка", "База")
            } else {
                ("Snapshot summary · Read only", "Branch", "Base")
            };
            view = view.child(div().text_sm().child(format!(
                "{title}\n{} #{} · {}\n{}\n{branch} · {}\n{base} · {}\nHEAD · {}\n{}",
                summary.task_id,
                summary.run,
                summary.snapshot_id,
                checkout.worktree,
                checkout.branch,
                checkout.base_sha,
                checkout.head_sha,
                summary.summary
            )));
            if let Some(details) = details {
                for (title, patch) in [("Run delta", &details.delta), ("All changes", &details.all)]
                {
                    view = view
                        .child(Label::new(format!(
                            "{} · {}",
                            label(title),
                            label(snapshot_status(patch.state))
                        )))
                        .child(div().text_sm().child(patch.text.clone()));
                }
                view = view.child(Label::new(label("Checks")));
                for check in &details.report.checks {
                    view = view.child(div().text_sm().child(format!(
                        "{} · {}\n{}",
                        label(if check.passed {
                            "Check passed"
                        } else {
                            "Failed"
                        }),
                        check.command.as_deref().unwrap_or("—"),
                        check.output
                    )));
                }
                view = view.child(div().text_sm().child(details.report.review.clone()));
                if let (Some(session), Some(displayed)) = (&self.session, &self.summary) {
                    for (index, item) in summary.attachments.iter().enumerate() {
                        if !session.can_read_attachment(summary, index) {
                            continue;
                        }
                        let displayed = displayed.clone();
                        let version = label(if item.kind == "old" {
                            "Before this attempt"
                        } else {
                            "After this attempt"
                        });
                        view = view.child(
                            Button::new(
                                ("snapshot-attachment", index),
                                format!("{version} · {} · {} B", item.path, item.size),
                            )
                            .disabled(self.busy)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.dispatch(Action::Attachment(displayed.clone(), index), cx)
                                },
                            )),
                        );
                    }
                }
                if let Some(text) = &self.artifact {
                    view = view.children(text.lines().map(|line| Label::new(line.to_owned())));
                }
            }
            return view;
        }
        let Some(current) = self.current().cloned() else {
            return view;
        };
        let summary = &current.summary;
        let history = |attempt: &agent_hub::client::review::Attempt| {
            let state = match attempt.state {
                RunState::Running => "Running",
                RunState::Completed => "Completed",
                RunState::Failed => "Failed",
                RunState::Interrupted => "Interrupted",
                RunState::Unknown => "Unknown",
            };
            let origin = attempt
                .rework_of
                .map(|source| format!(" · {} {}", label("Rework of attempt"), source))
                .unwrap_or_default();
            let operation = attempt
                .operation_id
                .as_ref()
                .map(|id| format!(" · {}", id.0))
                .unwrap_or_default();
            Label::new(format!(
                "#{} · {} {} · {} {} · {}{}{}",
                attempt.task_id,
                label("Step"),
                attempt.step,
                label("Attempt"),
                attempt.run,
                label(state),
                origin,
                operation
            ))
        };
        if self.pending.is_some() {
            return view
                .child(Label::new(summary.summary.clone()))
                .children(summary.history.iter().map(history));
        }
        view = view
            .child(Label::new(format!(
                "{} · {} · {} · {}",
                summary.mode,
                summary.base,
                summary.branch.as_deref().unwrap_or("—"),
                summary.sha.as_deref().unwrap_or("—")
            )))
            .child(Label::new(format!(
                "{} · {} — {}",
                summary.actual_root.as_deref().unwrap_or("—"),
                summary.started_at.as_deref().unwrap_or("—"),
                summary.finished_at.as_deref().unwrap_or("—")
            )))
            .child(
                h_flex().gap_2().children(
                    [
                        "Result summary",
                        "Result changes",
                        "Result checks",
                        "Saved files",
                        "Run history",
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, name)| {
                        Button::new(("section", index), label(name))
                            .toggle_state(self.page == index)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.page = index;
                                cx.notify();
                            }))
                    }),
                ),
            );
        match self.page {
            0 => {
                view = view
                    .child(Label::new(summary.summary.clone()))
                    .child(Label::new(summary.snapshot_id.clone()));
                if current.allows("tasks.accept") {
                    view = view.child(self.button("Accept status only", Action::Accept, cx))
                }
            }
            1 => {
                view = view.child(
                    h_flex().children(["Run delta", "All changes"].into_iter().enumerate().map(
                        |(index, title)| {
                            Button::new(("scope", index), label(title))
                                .toggle_state(self.all == (index == 1))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.all = index == 1;
                                    this.plan = None;
                                    cx.notify()
                                }))
                        },
                    )),
                );
                for (index, run) in self
                    .saved
                    .keys()
                    .filter(|run| run.0 == summary.task_id && run.1 != summary.run.get())
                    .enumerate()
                {
                    let run = run.clone();
                    view = view.child(
                        Button::new(
                            ("compare", index),
                            format!("{} · {}", label("Compare attempts"), run.1),
                        )
                        .toggle_state(self.compare.as_ref() == Some(&run))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.compare = if this.compare.as_ref() == Some(&run) {
                                None
                            } else {
                                Some(run.clone())
                            };
                            cx.notify()
                        })),
                    );
                }
                for result in std::iter::once(&current)
                    .chain(self.compare.as_ref().and_then(|run| self.saved.get(run)))
                {
                    let diff = if self.all { &result.all } else { &result.delta };
                    let status = snapshot_status(diff.state);
                    view = view
                        .child(Label::new(format!(
                            "{} {} · {}",
                            label("Attempt"),
                            result.summary.run,
                            label(status)
                        )))
                        .children(diff.text.lines().map(|line| Label::new(line.to_owned())));
                }
                if self.all {
                    view = view.child(Label::new(label("Switch to run delta to comment")))
                } else if self.compare.is_none()
                    && current.delta.state == State::Complete
                    && current.allows("review.preview")
                {
                    for (index, note) in changed_lines(&current.delta.text).into_iter().enumerate()
                    {
                        let title = format!(
                            "{} · {}:{} · {}",
                            label(if note.side == wire::Side::Old {
                                "Before"
                            } else {
                                "After"
                            }),
                            note.path,
                            note.line,
                            note.fragment
                        );
                        let snapshot = current.key();
                        view = view.child(Button::new(("line", index), title).on_click(
                            cx.listener(move |this, _, window, cx| {
                                let entries = this.drafts.entry(snapshot.clone()).or_default();
                                if entries.len() < 32
                                    && !entries.iter().any(|(line, _)| line == &note)
                                {
                                    entries.push((
                                        note.clone(),
                                        cx.new(|cx| {
                                            let mut editor = Editor::single_line(window, cx);
                                            editor.set_placeholder_text(
                                                UiLanguage::label(cx, "Add comment"),
                                                window,
                                                cx,
                                            );
                                            editor
                                        }),
                                    ));
                                }
                                this.plan = None;
                                cx.notify();
                            }),
                        ));
                    }
                }
                if !self.all && self.compare.is_none() {
                    if let Some(inputs) = self.drafts.get(&current.key()) {
                        for (index, (note, editor)) in inputs.iter().enumerate() {
                            let key = current.key();
                            view = view
                                .child(Label::new(format!(
                                    "{}:{} · {}",
                                    note.path, note.line, note.fragment
                                )))
                                .child(
                                    h_flex()
                                        .h(px(36.))
                                        .flex_shrink_0()
                                        .child(crate::memory::input(editor, cx))
                                        .child(
                                            Button::new(("remove-note", index), label("Remove"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(inputs) = this.drafts.get_mut(&key)
                                                        && index < inputs.len()
                                                    {
                                                        inputs.remove(index);
                                                        this.plan = None;
                                                        cx.notify();
                                                    }
                                                })),
                                        ),
                                );
                        }
                        if current.allows("review.preview") && !inputs.is_empty() {
                            view = view.child(self.button("Review comments", Action::Preview, cx));
                        }
                    }
                    if let Some((plan, _)) = &self.plan {
                        if let Some(execution) = plan.execution() {
                            let ru = matches!(language, UiLanguage::Russian);
                            let model = execution.model.as_deref().unwrap_or(if ru {
                                "Модель неизвестна"
                            } else {
                                "Unknown model"
                            });
                            let network = match (ru, execution.network) {
                                (true, true) => "Возможен доступ к сети",
                                (true, false) => "Без сети",
                                (false, true) => "Network access possible",
                                (false, false) => "Offline",
                            };
                            let approval = if ru {
                                "Подтверждения"
                            } else {
                                "Approvals"
                            };
                            let checks = if ru { "Проверки" } else { "Checks" };
                            let unknown = if ru {
                                "Провайдер неизвестен"
                            } else {
                                "Unknown provider"
                            };
                            if let Some(policy) = &execution.effective {
                                view = view.child(div().text_sm().child(format!(
                                    "{} · {} · {} · {} · {} · {}",
                                    label("Mode"),
                                    policy.mode,
                                    label("Effort"),
                                    policy.effort.as_deref().unwrap_or("—"),
                                    label("Source writable"),
                                    label(if policy.source_writable { "Yes" } else { "No" })
                                )));
                            }
                            view=view.child(div().text_sm().child(format!("{} · {} · {model} · {}\n{unknown} · {network} · {approval} · {}\n{checks} · {}",execution.agent,execution.cli,execution.policy,execution.effective.as_ref().map_or(execution.approval.as_str(),|value|value.approval.as_str()),execution.checks.join("\n"))));
                        }
                        view = view
                            .children(
                                plan.prompt()
                                    .lines()
                                    .map(|line| Label::new(line.to_owned())),
                            )
                            .child(self.button("Confirm rework", Action::Rework, cx));
                    }
                }
            }
            2 => {
                #[cfg(feature = "git-context-test")]
                if self.copy_path().is_some() {
                    view = view.child(self.button(
                        "Repeat in task copy",
                        Action::Stage(Stage::Repeat),
                        cx,
                    ));
                }
                #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                if summary.mode != "isolated"
                    && self.endpoint.is_remote()
                    && let Some(checkout) = &summary.checkout
                {
                    view = view
                        .child(Label::new(format!(
                            "{} · {} · {}",
                            checkout.worktree, checkout.branch, checkout.head_sha
                        )))
                        .child(
                            Button::new(
                                "remote-checkout",
                                label("Verify and open SSH copy for a manual check"),
                            )
                            .disabled(self.busy || self.session.is_none())
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.open_remote_check(window, cx)
                                }),
                            ),
                        );
                }
                if summary.mode == "isolated" {
                    view = view.child(div().text_sm().child(UiLanguage::label(
                        cx,
                        agent_hub::client::git_preview::NO_SOURCE_PROTECTION,
                    )));
                } else if self.session.is_some()
                    && self.copy_path().is_some()
                    && summary.checkout.is_some()
                {
                    for (index, path) in
                        crate::context::available_checks(self.project.read(cx), &self.root, cx)
                            .into_iter()
                            .enumerate()
                    {
                        if agent_hub::review::transfer::trusted_runner(std::path::Path::new(
                            path.path.as_unix_str(),
                        ))
                        .is_none()
                        {
                            view = view.child(Label::new(label("No trusted system runner")));
                            continue;
                        }
                        view = view.child(
                            Button::new(
                                ("repeat-python", index),
                                format!(
                                    "{} · {} {}",
                                    label("Repeat in task copy"),
                                    crate::context::check_command(path.path.as_unix_str()).0,
                                    path.path.as_unix_str()
                                ),
                            )
                            .disabled(self.busy)
                            .tab_index(index as isize)
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.repeat_check(path.clone(), cx),
                            )),
                        );
                    }
                }
                for check in &current.report.checks {
                    view = view
                        .child(Label::new(format!(
                            "{} {}",
                            if check.passed { "✓" } else { "×" },
                            check.command.as_deref().unwrap_or("—")
                        )))
                        .children(check.output.lines().map(|line| Label::new(line.to_owned())));
                }
                view = view.child(Label::new(current.report.review.clone()));
            }
            3 => {
                if self.session.is_some() {
                    if let Some(copy) = self.copy_path() {
                        view = view.child(
                            Button::new("worktree", label("Open registered worktree")).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    let Some(view) = this.current().cloned() else {
                                        return;
                                    };
                                    let root = this.root.clone();
                                    let copy = copy.clone();
                                    cx.spawn(async move |this, cx| {
                                        let checked = validate_live_copy(&view, &root, &copy).await;
                                        this.update(cx, |this, cx| {
                                            if checked.is_ok()
                                                && this.current().is_some_and(|active| {
                                                    Arc::ptr_eq(active, &view)
                                                })
                                                && this.copy_path().as_ref() == Some(&copy)
                                                && this.valid.load(Ordering::Acquire)
                                                && this.permitted(cx)
                                                && this.session.is_some()
                                                && let Some(owner) = this.owner.upgrade()
                                            {
                                                workspace::open_paths(
                                                    std::slice::from_ref(&copy),
                                                    owner.read(cx).app_state().clone(),
                                                    workspace::OpenOptions {
                                                        open_mode: workspace::OpenMode::NewWindow,
                                                        ..Default::default()
                                                    },
                                                    cx,
                                                )
                                                .detach_and_log_err(cx);
                                            } else {
                                                this.message = "File unavailable";
                                                cx.notify();
                                            }
                                        })
                                    })
                                    .detach_and_log_err(cx);
                                }),
                            ),
                        );
                        if let Some(note) = self.mismatch.clone() {
                            view = view.child(
                                Button::new("current", label("Open current version")).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.visit(note.clone(), Visit::Current, window, cx)
                                    }),
                                ),
                            );
                        }
                        for (index, note) in changed_lines(&current.delta.text)
                            .into_iter()
                            .filter(|note| note.side == wire::Side::New)
                            .enumerate()
                        {
                            let target = note.clone();
                            view = view.child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(Label::new(format!("{}:{}", note.path, note.line)))
                                    .child(
                                        Button::new(("file", index), label("Open file")).on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.visit(target.clone(), Visit::File, window, cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(("symbols", index), label("Choose symbol"))
                                            .toggle_state(self.symbol_line == Some(index))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.symbol_line = (this.symbol_line
                                                    != Some(index))
                                                .then_some(index);
                                                cx.notify();
                                            })),
                                    ),
                            );
                            if self.symbol_line == Some(index) {
                                view = view.child(div().child(note.fragment.clone()));
                                for (column, symbol) in symbols(&note.fragment) {
                                    let mut row =
                                        h_flex().flex_wrap().gap_1().child(Label::new(format!(
                                            "{} · {}",
                                            note.fragment[..column].chars().count() + 1,
                                            symbol
                                        )));
                                    for (title, visit) in [
                                        ("Go to definition", Visit::Definition(column)),
                                        ("Find references", Visit::References(column)),
                                    ] {
                                        let target = note.clone();
                                        row = row.child(
                                            Button::new((title, column), label(title)).on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.visit(target.clone(), visit, window, cx)
                                                }),
                                            ),
                                        );
                                    }
                                    view = view.child(row);
                                }
                            }
                        }
                    } else {
                        view = view.child(Label::new(label("File unavailable")));
                    }
                }
                for file in &summary.files {
                    view = view.child(Label::new(format!("{} · {}", file.path, file.status)))
                }
                for (index, item) in summary.attachments.iter().enumerate() {
                    if !readable(item) {
                        view = view.child(Label::new(format!(
                            "{} · {} B · {}",
                            item.path,
                            item.size,
                            label("No verified content available")
                        )));
                        continue;
                    }
                    view =
                        view.child(
                            Button::new(
                                ("attachment", index),
                                format!("{} · {} · {} B", item.path, item.kind, item.size),
                            )
                            .disabled(self.busy)
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.dispatch(Action::File(index), cx),
                            )),
                        );
                }
                if let Some(text) = &self.artifact {
                    view = view.children(text.lines().map(|line| Label::new(line.to_owned())))
                }
            }
            _ => {
                view = view.children(summary.history.iter().map(history));
            }
        }
        if self.page == 1
            && self.session.is_some()
            && self.copy_path().is_some_and(|copy| copy != self.root)
            && self.compare.is_none()
        {
            view = view.child(
                Button::new(
                    "inspect",
                    label(
                        if supported_modes(&current.all.text)
                            && supported_modes(&current.delta.text)
                        {
                            "Review live Git changes"
                        } else {
                            "Use manual Git"
                        },
                    ),
                )
                .disabled(
                    self.busy
                        || !supported_modes(&current.all.text)
                        || !supported_modes(&current.delta.text),
                )
                .on_click(cx.listener(|this, _, _, cx| this.inspect(cx))),
            );
            if let Some(transfer) = &self.transfer {
                view = view.child(Label::new(format!(
                    "{} · {}",
                    label("Target branch"),
                    transfer.branch()
                )));
                if !transfer.matches_patch(&current.all.text) {
                    view = view.child(
                        Label::new(label("Live patch differs from saved text"))
                            .color(Color::Warning),
                    );
                }
                for (index, block) in transfer.blocks().iter().enumerate() {
                    view = view
                        .child(
                            Button::new(
                                ("block", index),
                                format!(
                                    "{} {}",
                                    if self.selected_blocks.contains(&index) {
                                        "☑"
                                    } else {
                                        "☐"
                                    },
                                    index + 1
                                ),
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.selected_blocks.contains(&index) {
                                        this.selected_blocks.retain(|number| *number != index)
                                    } else {
                                        this.selected_blocks.push(index)
                                    }
                                    cx.notify()
                                },
                            )),
                        )
                        .children(block.lines().map(|line| Label::new(line.to_owned())));
                }
                view = view.child(
                    Button::new("apply", label("Apply selected hunks"))
                        .disabled(self.busy || self.selected_blocks.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                );
            }
        }
        view
    }
}
impl Live {
    fn copy_path(&self) -> Option<PathBuf> {
        if self.endpoint.is_remote() {
            return None;
        }
        let view = self.current()?;
        let copy = PathBuf::from(view.summary.actual_root.as_ref()?);
        if self.endpoint.is_working() && !view.checkout_matches(&copy) {
            return None;
        }
        self.copy
            .as_ref()?
            .matches(&self.root, &copy)
            .then_some(copy)
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn open_remote_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .current()
            .is_none_or(|view| view.summary.mode == "isolated")
            || !self.endpoint.is_remote()
            || self.busy
            || !self.permitted(cx)
        {
            return;
        }
        let Some(view) = self.current().cloned() else {
            return;
        };
        let Some(checkout) = &view.summary.checkout else {
            return;
        };
        let path = PathBuf::from(&checkout.worktree);
        let Some(mut session) = self.session.take() else {
            return;
        };
        self.busy = true;
        cx.notify();
        let original = view.clone();
        let job = cx.background_spawn(async move {
            let checked = session.verify_repeat(&original);
            (session, checked)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (session, checked) = job.await;
            let open = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                cx.notify();
                if !this.permitted(cx) || !this.valid.load(Ordering::Acquire) {
                    this.clear_projection();
                    return None;
                }
                this.session = Some(session);
                this.message = "Review changed. Preview again.";
                if checked.is_err()
                    || !this
                        .current()
                        .is_some_and(|active| Arc::ptr_eq(active, &view))
                {
                    return None;
                }
                let task = crate::subscription::Subscription::visit_remote(
                    &this.source,
                    vec![path],
                    window,
                    cx,
                )
                .log_err()?;
                this.message = "";
                Some(task)
            })?;
            if let Some(open) = open
                && open.await.is_err()
            {
                this.update(cx, |this, cx| {
                    this.message = "File unavailable";
                    cx.notify();
                })?;
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach_and_log_err(cx);
    }

    fn repeat_check(&mut self, path: project::ProjectPath, cx: &mut Context<Self>) {
        let (Some(copy), Some(view)) = (self.copy_path(), self.current().cloned()) else {
            return;
        };
        if self.busy || self.session.is_none() || !self.permitted(cx) {
            return;
        }
        let root = self.root.clone();
        let relative = PathBuf::from(path.path.as_unix_str());
        let Some(mut session) = self.session.take() else {
            return;
        };
        let original = view.clone();
        let job = cx.background_spawn(async move {
            let checked = session.verify_repeat(&original);
            (session, checked)
        });
        self.busy = true;
        self.detail.clear();
        cx.spawn(async move |this, cx| {
            let (session, checked) = job.await;
            this.update(cx, |live, cx| {
                if live.valid.load(Ordering::Acquire) && live.permitted(cx) {
                    live.session = Some(session);
                }
            })?;
            let result =
                async {
                    checked?;
                    validate_live_copy(&view, &root, &copy).await?;
                    agent_hub::review::transfer::run_check(
                        &copy,
                        &relative,
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(30)),
                        || {
                            this.read_with(cx, |live, cx| {
                                live.valid.load(Ordering::Acquire)
                                    && live.permitted(cx)
                                    && live.directory_matches()
                                    && live.copy_path().as_ref() == Some(&copy)
                                    && live.session.is_some()
                                    && live
                                        .current()
                                        .is_some_and(|active| Arc::ptr_eq(active, &view))
                                    && crate::context::available_checks(
                                        live.project.read(cx),
                                        &root,
                                        cx,
                                    )
                                    .contains(&path)
                                    && !live.project.read(cx).opened_buffers(cx).iter().any(
                                        |buffer| {
                                            let buffer = buffer.read(cx);
                                            buffer.is_dirty()
                                                && buffer
                                                    .file()
                                                    .and_then(|file| file.file_system_abs_path(cx))
                                                    .is_some_and(|file| file.starts_with(&copy))
                                        },
                                    )
                            })
                            .unwrap_or(false)
                        },
                    )
                    .await
                }
                .await;
            this.update(cx, |live, cx| {
                live.busy = false;
                if live.valid.load(Ordering::Acquire)
                    && live.permitted(cx)
                    && live
                        .current()
                        .is_some_and(|active| Arc::ptr_eq(active, &view))
                {
                    live.detail = match result {
                        Ok(report) if report.script.current() => format!(
                            "{} · {}
{}",
                            relative.display(),
                            report
                                .status
                                .map_or_else(|| "—".into(), |status| status.to_string()),
                            crate::context::checked_output(&report)
                        ),
                        _ => UiLanguage::current(cx)
                            .translate("Review changed. Preview again.")
                            .to_string(),
                    };
                }
                cx.notify()
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }
    fn can_apply(&self, transfer: &Transfer, cx: &App) -> bool {
        let Some(copy) = self.copy_path() else {
            return false;
        };
        if self.session.is_none()
            || !self.valid.load(Ordering::Acquire)
            || !self.directory_matches()
            || !self.permitted(cx)
        {
            return false;
        }
        !self
            .project
            .read(cx)
            .opened_buffers(cx)
            .iter()
            .any(|buffer| {
                let buffer = buffer.read(cx);
                buffer.is_dirty()
                    && buffer
                        .file()
                        .and_then(|file| file.file_system_abs_path(cx))
                        .is_some_and(|path| {
                            transfer
                                .paths()
                                .any(|file| path == self.root.join(file) || path == copy.join(file))
                        })
            })
    }
    fn inspect(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.session.is_none() || !self.directory_matches() || !self.permitted(cx) {
            return;
        }
        self.transfer = None;
        self.selected_blocks.clear();
        self.message = "Use manual Git";
        let (Some(copy), Some(view)) = (self.copy_path(), self.current().cloned()) else {
            cx.notify();
            return;
        };
        if !supported_modes(&view.all.text)
            || !supported_modes(&view.delta.text)
            || view.all.state != State::Complete
            || view.delta.state != State::Complete
            || view.all.files.iter().any(|file| file.binary)
        {
            cx.notify();
            return;
        }
        let root = self.root.clone();
        self.busy = true;
        let job = cx.background_spawn(async move {
            let sha = view.summary.sha.as_deref().context("Missing SHA")?;
            validate_live_copy(&view, &root, &copy).await?;
            let transfer = Transfer::inspect(&copy, &root, sha).await?;
            ensure!(
                transfer.source_head() == sha
                    && Some(transfer.source_branch()) == view.summary.branch.as_deref(),
                "Wrong checkout"
            );
            Ok::<_, anyhow::Error>(transfer)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if let Ok(transfer) = result
                    && this.can_apply(&transfer, cx)
                {
                    this.transfer = Some(transfer);
                    this.message = "";
                }
                cx.notify()
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }
    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(transfer) = self.transfer.take() else {
            return;
        };
        let choice = std::mem::take(&mut self.selected_blocks);
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = transfer
                .apply(&choice, || {
                    this.read_with(cx, |this, cx| this.can_apply(&transfer, cx))
                        .unwrap_or(false)
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.message = if result.is_ok() {
                    "Selected hunks applied"
                } else {
                    "Use manual Git"
                };
                cx.notify()
            })
        })
        .detach_and_log_err(cx);
        cx.notify()
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    File,
    Definition(usize),
    References(usize),
    Current,
}
fn line_matches(text: &str, line: usize, fragment: &str) -> bool {
    text.lines().nth(line) == Some(fragment.strip_suffix('\r').unwrap_or(fragment))
}

fn symbols(fragment: &str) -> impl Iterator<Item = (usize, &str)> {
    fragment
        .match_indices(|c: char| c == '_' || c.is_alphabetic())
        .filter(|(index, _)| {
            fragment
                .get(..*index)
                .and_then(|prefix| prefix.chars().next_back())
                .is_none_or(|c| c != '_' && !c.is_alphanumeric())
        })
        .map(|(index, _)| {
            let tail = &fragment[index..];
            let end = tail
                .find(|c: char| c != '_' && !c.is_alphanumeric())
                .unwrap_or(tail.len());
            (index, &tail[..end])
        })
}

#[test]
fn review_symbol_offsets_preserve_the_snapshot() {
    let fragment = "  имя = foo(foo)\r";
    assert!(line_matches("x\r\n  имя = foo(foo)\r\n", 1, fragment));
    assert!(line_matches("x\n  имя = foo(foo)\n", 1, fragment));
    assert!(!line_matches("x\n  имя = foo(foo) \n", 1, fragment));
    assert_eq!(
        symbols(fragment).collect::<Vec<_>>(),
        [(2, "имя"), (11, "foo"), (15, "foo")]
    );
}

async fn validate_live_copy(view: &ResultView, root: &Path, copy: &Path) -> Result<()> {
    if view.summary.mode == "workspace" {
        ensure!(root == copy, "Wrong workspace");
        return Ok(());
    }
    agent_hub::review::transfer::verify_checkout(
        root,
        copy,
        view.summary.branch.as_deref().context("Missing branch")?,
        view.summary.sha.as_deref().context("Missing SHA")?,
    )
    .await
}

impl Live {
    fn visit(
        &mut self,
        note: wire::Comment,
        visit: Visit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(copy), Some(view)) = (self.copy_path(), self.current().cloned()) else {
            return;
        };
        let root = self.root.clone();
        cx.spawn_in(window, async move |this, cx| {
            let checked = validate_live_copy(&view, &root, &copy).await;
            this.update_in(cx, |live, window, cx| {
                if checked.is_ok()
                    && live
                        .current()
                        .is_some_and(|current| Arc::ptr_eq(current, &view))
                    && live.copy_path().as_ref() == Some(&copy)
                {
                    live.visit_verified(note, visit, window, cx);
                } else {
                    live.message = "File unavailable";
                    cx.notify();
                }
            })
        })
        .detach_and_log_err(cx)
    }
    fn visit_verified(
        &mut self,
        note: wire::Comment,
        visit: Visit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(copy) = self.copy_path() else { return };
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if !self.valid.load(Ordering::Acquire)
            || !self.permitted(cx)
            || !self.directory_matches()
            || self.session.is_none()
        {
            return;
        }
        let path = copy.join(&note.path);
        if !path.starts_with(&copy)
            || !path.is_file()
            || path.canonicalize().ok().as_ref() != Some(&path)
        {
            self.message = "File unavailable";
            cx.notify();
            return;
        }
        let Ok(identity) = Directory::capture(&copy) else {
            return;
        };
        let Ok(file) = std::fs::read_to_string(&path) else {
            self.message = "File unavailable";
            cx.notify();
            return;
        };
        let line = note.line.get() as usize - 1;
        if visit != Visit::Current
            && (!line_matches(&file, line, &note.fragment)
                || self
                    .project
                    .read(cx)
                    .opened_buffers(cx)
                    .iter()
                    .any(|buffer| {
                        let buffer = buffer.read(cx);
                        buffer
                            .file()
                            .and_then(|file| file.file_system_abs_path(cx))
                            .as_ref()
                            == Some(&path)
                            && buffer.is_dirty()
                    }))
        {
            self.mismatch = Some(note);
            self.message = "File differs from snapshot";
            cx.notify();
            return;
        }
        self.symbol_line = None;
        self.mismatch = None;
        self.message = "";
        let job = owner.update(cx, |workspace, cx| {
            workspace.open_abs_path(path.clone(), workspace::OpenOptions::default(), window, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let item = job.await?;
            if visit == Visit::Current {
                return Ok::<(), anyhow::Error>(());
            }
            let editor = item.downcast::<Editor>().context("Expected text editor")?;
            this.update_in(cx, |this, window, cx| {
                if this.copy_path().as_ref() != Some(&copy)
                    || !identity.matches(&copy)
                    || path.canonicalize().ok().as_ref() != Some(&path)
                    || !this.valid.load(Ordering::Acquire)
                    || !this.permitted(cx)
                {
                    return;
                }
                editor.update(cx, |editor, cx| {
                    let text = editor.text(cx);
                    if editor.is_dirty(cx) || !line_matches(&text, line, &note.fragment) {
                        this.mismatch = Some(note.clone());
                        this.message = "File differs from snapshot";
                        return;
                    }
                    let offset = text
                        .split_inclusive('\n')
                        .take(line)
                        .map(str::len)
                        .sum::<usize>()
                        + match visit {
                            Visit::Definition(column) | Visit::References(column) => column,
                            _ => note.fragment.len() - note.fragment.trim_start().len(),
                        };
                    editor.change_selections(
                        editor::SelectionEffects::default(),
                        window,
                        cx,
                        |selections| {
                            selections.select_ranges(std::iter::once(
                                editor::MultiBufferOffset(offset)
                                    ..editor::MultiBufferOffset(offset),
                            ))
                        },
                    );
                    match visit {
                        Visit::Definition(_) => editor
                            .go_to_definition(
                                &editor::actions::GoToDefinition::default(),
                                window,
                                cx,
                            )
                            .detach_and_log_err(cx),
                        Visit::References(_) => {
                            if let Some(job) = editor.find_all_references(
                                &editor::actions::FindAllReferences::default(),
                                window,
                                cx,
                            ) {
                                job.detach_and_log_err(cx)
                            }
                        }
                        _ => {}
                    }
                })
            })?;
            Ok(())
        })
        .detach_and_log_err(cx);
    }
}

fn snapshot_status(state: State) -> &'static str {
    match state {
        State::Complete => "Saved result",
        State::Unavailable => "Snapshot data unavailable",
        State::Empty => "No changes",
        State::Legacy => "Legacy snapshot",
        State::Truncated => "Incomplete snapshot",
    }
}
