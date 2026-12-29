mod collaboration;
mod context_preview;
mod inbox;
mod prepared;
pub(super) use prepared::RemoteStarts;
mod queues;
use super::Subscription;
use crate::{
    memory::field,
    task_route::{Form, Route},
};
use agent_hub::client::agent_hub::{
    Snapshot,
    tasks::{Command, Response},
    wire::*,
};
use agent_hub::client::journal;
use editor::{Editor, EditorEvent};
use gpui::{Entity, FocusHandle, Focusable};
use settings::UiLanguage;
use std::{collections::HashMap, num::NonZeroU32, sync::Arc};
use ui::prelude::*;
use util::ResultExt;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
enum Control {
    ChooseAgent(String, u64),
    ListSaved,
    CheckSaved(Uuid),
    FinishSaved(Uuid),
    Collaborate(collaboration::ButtonAction),
    RunCheck(project::ProjectPath),
    Git(prepared::Action),
    Context(context_preview::ButtonAction),
    Decision(inbox::Action),
    Queue(queues::ButtonAction),
    CancelTarget,
    DiscardDraft,
    CopyDraft,
    Transfer,
    Step(String, NonZeroU32),
    ProjectFilter,
    DesktopSettings(String),
    ProjectQuery,
    Compare,
    Keep,
    Reload,
    Options,
    OptionField(usize),
    SaveOptions,
    Check,
    Finish,
    FinishStart,
    CheckStart,
    Filter,
    Copies,
    Visit(String),
    Search,
    Archive,
    New,
    Open(String),
    Back,
    Title,
    Prompt,
    Create,
    Save,
    Preview,
    Launch,
    Retry(NonZeroU32),
    Resume,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Start,
    Retry(NonZeroU32),
    Resume,
}

impl Action {
    fn method(self) -> &'static str {
        match self {
            Self::Start => "tasks.start",
            Self::Retry(_) => "tasks.retry",
            Self::Resume => "tasks.resume",
        }
    }

    fn can_preview(self, snapshot: &Snapshot, card: &Card) -> bool {
        if snapshot.missing_policy {
            return false;
        }
        if snapshot.configured_context && self != Self::Start {
            allowed(card, self.method())
                && match self {
                    Self::Retry(run) => {
                        snapshot
                            .view
                            .results
                            .iter()
                            .filter(|attempt| attempt.task_id == card.task_id)
                            .map(|attempt| attempt.run)
                            .max()
                            == Some(run)
                    }
                    _ => true,
                }
        } else {
            allowed(card, "tasks.preview")
        }
    }
    fn preview(
        self,
        snapshot: &Snapshot,
        card: &Card,
        text: String,
    ) -> Result<Preview, &'static str> {
        if !self.can_preview(snapshot, card) {
            return Err("Task action unavailable");
        }
        let runs = snapshot
            .view
            .results
            .iter()
            .filter(|attempt| attempt.task_id == card.task_id)
            .collect::<Vec<_>>();
        if runs.len() >= 32 {
            return Err("Attempt limit reached (32)");
        }
        if text.len() > 16384 {
            return Err("Instructions exceed 16,384 UTF-8 bytes");
        }
        let (action, run, instructions) = match self {
            Self::Start if runs.is_empty() => ("start", None, None),
            Self::Retry(run) if runs.iter().any(|attempt| attempt.run == run) => (
                "retry",
                Some(run),
                (!text.trim().is_empty()).then_some(text),
            ),
            Self::Resume if !runs.is_empty() => {
                if text.trim().is_empty() {
                    return Err("Enter continuation instructions");
                }
                ("resume", None, Some(text))
            }
            _ => return Err("Choose a source attempt"),
        };
        Ok(Preview {
            index: None,
            project_id: snapshot.view.project_id.clone(),
            task_id: card.task_id.clone(),
            expected_revision: card.revision,
            action: Some(action.into()),
            run,
            instructions,
        })
    }
}

fn allowed(card: &Card, method: &str) -> bool {
    !card.archived && card.allowed_actions.iter().any(|name| name == method)
}

struct Confirmation {
    execution: Option<Box<(g06::Execution, String)>>,
    snapshot: Arc<Snapshot>,
    request: Preview,
    plan: Plan,
    action: Action,
}
fn plan_details(plan: &Plan, details: Option<&(g06::Execution, String)>, ru: bool) -> String {
    let Some((execution, digest)) = details else {
        return format!(
            "{} · {} · {}",
            plan.agent,
            plan.model.as_deref().unwrap_or_default(),
            plan.policy
        );
    };
    let language = board_language(ru);
    let unknown = language.translate("unknown");
    let model = plan
        .model
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(unknown);
    let provider = plan
        .provider
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(unknown);
    let mode = execution
        .effective
        .as_ref()
        .map(|value| value.mode.as_str())
        .or(execution.mode.as_deref())
        .unwrap_or_else(|| language.translate("inherited"));
    let network = language.translate(if execution.network { "possible" } else { "no" });
    let approval = execution
        .effective
        .as_ref()
        .map_or(execution.approval.as_str(), |value| value.approval.as_str());
    let effort = execution.effort.as_deref().unwrap_or("—");
    let tr = |text: &'static str| language.translate(text);
    let details = format!(
        "{} {model} · {} {provider}\n{} {mode} · {} {network} · {} {approval} · {} {effort}\n{}",
        tr("Model:"),
        tr("Provider:"),
        tr("Access mode:"),
        tr("Network:"),
        tr("Approval:"),
        tr("Effort:"),
        tr("Workspace writes allowed")
    );
    format!(
        "#{} · {} · {} · {} · {}\n{details}\nSHA256 {digest}",
        plan.last_run.map_or(0, NonZeroU32::get),
        plan.agent,
        execution.cli,
        execution.workspace,
        plan.policy
    )
}

#[test]
fn followup_discloses_unknown_recipient_without_changing_prompt() -> anyhow::Result<()> {
    let plan: Plan = serde_json::from_value(
        serde_json::json!({"project_id":"p","task_id":"1","rules_revision":"7","last_run":2,"agent":"fixture","prompt":"original","base":"workspace","policy":"configured","preview_id":"followup:test"}),
    )?;
    let execution = serde_json::from_value(
        serde_json::json!({"agent":"fixture","cli":"fixture","policy":"configured","approval":"provider","network":true,"checks":[],"workspace":"workspace","source_writable":true}),
    )?;
    let details = (execution, "digest".into());
    for (ru, fields) in [
        (
            true,
            [
                "Модель: неизвестно",
                "Провайдер: неизвестно",
                "наследуется",
                "возможна",
                "Согласие: provider",
            ],
        ),
        (
            false,
            [
                "Model: unknown",
                "Provider: unknown",
                "inherited",
                "possible",
                "Approval: provider",
            ],
        ),
    ] {
        let text = plan_details(&plan, Some(&details), ru);
        assert!(fields.iter().all(|field| text.contains(field)));
        assert!(text.contains("SHA256 digest"));
        assert_eq!(plan.prompt, "original");
    }
    Ok(())
}

impl Confirmation {
    fn permitted(&self) -> bool {
        self.plan.wait_reason.is_none()
            && self
                .plan
                .allowed_actions
                .as_ref()
                .is_some_and(|methods| methods.iter().any(|name| name == self.action.method()))
    }
    fn launch(&self, operation_id: OperationId) -> Result<Command, &'static str> {
        if !self.permitted() {
            return Err("Launch not permitted by plan");
        }
        let project_id = self.request.project_id.clone();
        let task_id = self.request.task_id.clone();
        let expected_revision = self.request.expected_revision;
        let rules_revision = self.plan.rules_revision;
        let preview_id = self.plan.preview_id.clone();
        Ok(match self.action {
            Action::Start => Command::Start(Start {
                project_id,
                task_id,
                operation_id,
                expected_revision,
                rules_revision,
                preview_id,
            }),
            Action::Retry(run) => Command::Retry(Retry {
                project_id,
                task_id,
                operation_id,
                expected_revision,
                rules_revision,
                preview_id,
                run,
                instructions: self.request.instructions.clone(),
            }),
            Action::Resume => Command::Resume(Resume {
                project_id,
                task_id,
                operation_id,
                expected_revision,
                rules_revision,
                preview_id,
                instructions: self
                    .request
                    .instructions
                    .clone()
                    .ok_or("Enter continuation instructions")?,
            }),
        })
    }
}

fn waiting_text<'a>(
    state: QueueState,
    reason: &str,
    owner: Option<&'a str>,
    cards: &[Card],
) -> (&'static str, Option<&'a str>) {
    match (state, reason) {
        (QueueState::Paused, "previous_session") => ("Paused after a previous session", None),
        (QueueState::Paused, "paused") => ("Queue paused after error", None),
        (QueueState::Paused, _) => ("Paused", None),
        (QueueState::Waiting, "preparing") => ("Preparing run", None),
        (QueueState::Waiting, "slots_full") => ("All execution slots are busy", None),
        (QueueState::Waiting, "workspace_busy") => (
            "Working copy busy",
            owner.filter(|id| {
                !id.is_empty()
                    && cards
                        .iter()
                        .any(|card| !card.archived && card.task_id == *id)
            }),
        ),
        (QueueState::Waiting, _) => ("Waiting", None),
        (QueueState::Unknown, _) => ("Unknown", None),
    }
}

fn waiting_label(
    state: QueueState,
    reason: &str,
    owner: Option<&str>,
    view: &View,
    cx: &App,
) -> String {
    let (caption, id) = waiting_text(state, reason, owner, &view.tasks);
    let caption = UiLanguage::label(cx, caption);
    match id {
        Some(id) => format!("{caption} · #{id}"),
        None => caption.to_owned(),
    }
}

fn queued_label(item: &Queued, view: &View, cx: &App) -> String {
    waiting_label(
        item.state,
        &item.reason,
        item.occupied_by.as_deref(),
        view,
        cx,
    )
}

fn reason(kind: Kind) -> &'static str {
    match kind {
        Kind::AccessDenied | Kind::WrongProject | Kind::Expired => "No write access",
        Kind::OperationConflict => "Operation conflict. Verify manually",
        Kind::OutcomeUnknown => "Outcome unknown. Verify manually",
        Kind::StaleRevision | Kind::StaleRun | Kind::StaleResult => "Task changed. Reopen the task",
        Kind::StaleRules => "Rules changed. Preview again",
        Kind::Busy => "Hub is busy. Preview again",
        Kind::Unsupported => "Task action unavailable",
        Kind::LimitExceeded => "Hub limit exceeded",
        _ => "Hub request failed",
    }
}

const FIELDS: [&str; 3] = ["Model", "Mode", "Effort"];

#[derive(Clone, Default)]
struct Fields {
    prompt: Option<String>,
    options: Option<[String; 3]>,
}
impl Fields {
    fn for_revision(known: Option<&(Counter, Fields)>, revision: Counter) -> Option<&Fields> {
        known
            .filter(|(saved, _)| saved.0 == revision.0)
            .map(|(_, fields)| fields)
    }

    fn from_reply(reply: GetTaskReply) -> Self {
        Self {
            prompt: reply.prompt,
            options: reply.options.map(|options| {
                [
                    options.model.unwrap_or_default(),
                    options.mode.unwrap_or_default(),
                    options.effort.unwrap_or_default(),
                ]
            }),
        }
    }
    fn describe(&self, cx: &App) -> String {
        let mut lines = self.prompt.clone().into_iter().collect::<Vec<_>>();
        if let Some(values) = &self.options {
            for (name, value) in FIELDS.into_iter().zip(values) {
                lines.push(format!("{} · {value}", UiLanguage::label(cx, name)));
            }
        }
        lines.join("\n")
    }
}

fn merge_options(
    original: Option<&[String; 3]>,
    mut local: [String; 3],
    current: &[String; 3],
) -> [String; 3] {
    for (index, (value, new)) in local.iter_mut().zip(current).enumerate() {
        if original
            .and_then(|values| values.get(index))
            .is_none_or(|old| old == value)
        {
            value.clone_from(new);
        }
    }
    local
}

#[derive(Clone)]
struct Draft {
    title: String,
    text: String,
    action: Action,
    revision: Option<Counter>,
    options: [String; 3],
}

const UNVERIFIED_ARCHIVE: &str = "Archive receipt does not match. Check again with an updated Hub";

#[derive(Clone)]
pub(super) struct PendingCreation {
    endpoint_at_open: Option<agent_hub::client::connection::Endpoint>,
    command: Create,
    session: Uuid,
    root: String,
    checkout: String,
    previous: std::collections::HashSet<String>,
    choice: Option<context_preview::TargetChoice>,
}

struct Recovery {
    replaced: Option<Arc<Draft>>,
    command: Command,
    text: String,
    error: Kind,
}

const FILTERS: [&str; 7] = [
    "All tasks",
    "Running",
    "Needs attention",
    "Queued",
    "Ready results",
    "No attempts",
    "Task history",
];
fn attempt_count(snapshot: &Snapshot, card: &Card) -> usize {
    snapshot
        .view
        .results
        .iter()
        .filter(|attempt| attempt.task_id == card.task_id)
        .count()
}
fn can_request_git(snapshot: &Snapshot, card: &Card) -> bool {
    snapshot.configured_git
        && !card.archived
        && card.status == TaskStatus::Planned
        && attempt_count(snapshot, card) == 0
        && !snapshot
            .view
            .active
            .iter()
            .any(|entry| entry.task_id == card.task_id)
        && !snapshot
            .view
            .queue
            .iter()
            .any(|entry| entry.task_id == card.task_id)
}

fn can_open_card(card: &Card, configured: bool) -> bool {
    actionable(card) || (configured && !card.archived)
}

fn actionable(card: &Card) -> bool {
    allowed(card, "tasks.preview") || allowed(card, "tasks.edit")
}

fn ordered<'a>(cards: &'a [Card], archive: bool, query: &str) -> Vec<&'a Card> {
    let query = query.to_lowercase();
    let mut result = cards
        .iter()
        .filter(|card| {
            card.archived == archive
                && format!("#{} {}", card.task_id, card.title.to_lowercase()).contains(&query)
        })
        .collect::<Vec<_>>();
    result.sort_by_key(|card| std::cmp::Reverse(card.task_id.parse::<u64>().unwrap_or_default()));
    result
}

pub(super) struct Board {
    endpoint_at_open: Option<agent_hub::client::connection::Endpoint>,
    receipt_store: Option<journal::Store>,
    saved_operations: Vec<journal::Record>,
    journal_result: Option<(Uuid, bool, &'static str)>,
    journal_valid: Arc<std::sync::atomic::AtomicBool>,
    collaboration: Option<collaboration::FormState>,
    bookmarks: super::Bookmarks,
    chats: HashMap<String, Arc<agent_hub::client::acp::Chat>>,
    git: Option<prepared::Flow>,
    pub(super) git_in_flight: bool,
    contexts: context_preview::Drafts,
    inbox: Option<inbox::FormState>,
    queues: queues::Queues,
    pub(super) overview: bool,
    source: Entity<Subscription>,
    session: Uuid,
    root: FocusHandle,
    route: Route<Control>,
    project_filter: Option<Entity<Editor>>,
    search: Entity<Editor>,
    title: Entity<Editor>,
    prompt: Entity<Editor>,
    archive: bool,
    editing: bool,
    chosen_agent: Option<(Uuid, String, u64)>,
    selected: Option<(String, Counter)>,
    action: Action,
    known: HashMap<String, (Counter, Fields)>,
    drafts: HashMap<Option<String>, Arc<Draft>>,
    comparison: Option<(Counter, Fields)>,
    fields: [Entity<Editor>; 3],
    options_open: bool,
    recovery: Option<Recovery>,
    #[cfg(all(unix, feature = "context-queue-test"))]
    queued_selection: Option<Receipt>,
    manual_start: Option<(String, OperationId)>,
    filter: usize,
    copies: Vec<(String, Option<agent_hub::memory::Directory>)>,
    confirmation: Option<Confirmation>,
    message: Option<&'static str>,
    busy: bool,

    _keys: gpui::Subscription,
}

impl Board {
    pub(super) fn new(
        source: Entity<Subscription>,
        root: FocusHandle,
        session: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&source, |this, _, cx| {
            this.reconcile_inbox(cx);
            this.refresh_context(cx);
            this.observe_queues(cx);
            this.refresh_messages(cx);
            if this.snapshot(cx).is_none() {
                this.journal_valid
                    .store(false, std::sync::atomic::Ordering::Release);
                this.saved_operations.clear();
                this.journal_result = None;
                this.copies.clear();
                this.close_extensions();
            }
            if this.confirmation.as_ref().is_some_and(|plan| {
                this.snapshot(cx)
                    .is_none_or(|snapshot| !Arc::ptr_eq(&snapshot, &plan.snapshot))
            }) {
                this.confirmation = None;
                this.message = Some("Preview expired. Preview again");
            }
            cx.notify();
        })
        .detach();
        let listener = cx.listener(|this, event: &gpui::KeystrokeEvent, window, cx| {
            if this.overview
                || !this.root.contains_focused(window, cx)
                || this.snapshot(cx).is_none()
            {
                return;
            }
            let key = &event.keystroke;
            let modifiers = key.modifiers;
            if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
                return;
            }
            let stops = &this.route.stops;
            let current = stops
                .iter()
                .position(|stop| stop.focus.contains_focused(window, cx));
            match key.key.as_str() {
                "escape" if this.contexts.open => this.activate(
                    Control::Context(context_preview::ButtonAction::Back),
                    window,
                    cx,
                ),
                "enter"
                    if current
                        .and_then(|index| stops.get(index))
                        .is_some_and(|stop| {
                            matches!(
                                stop.control,
                                Control::Context(context_preview::ButtonAction::Field(..))
                                    | Control::Context(context_preview::ButtonAction::Instructions)
                            )
                        }) =>
                {
                    return;
                }
                "escape" if this.inbox.is_some() => {
                    this.activate(Control::Decision(inbox::Action::Close), window, cx)
                }
                "escape" if this.queues.open => {
                    this.activate(Control::Queue(queues::ButtonAction::Back), window, cx)
                }
                "escape" if !this.editing && this.contexts.choice.is_some() => {
                    this.activate(Control::CancelTarget, window, cx)
                }
                "escape" if this.editing => this.activate(Control::Back, window, cx),
                "enter" if !modifiers.shift => {
                    let Some(stop) = current.and_then(|index| stops.get(index)) else {
                        return;
                    };
                    this.activate(stop.control.clone(), window, cx)
                }
                "tab" if !stops.is_empty() => {
                    let index = if modifiers.shift {
                        current
                            .unwrap_or(0)
                            .checked_sub(1)
                            .unwrap_or(stops.len() - 1)
                    } else {
                        current.map_or(0, |index| (index + 1) % stops.len())
                    };
                    if let Some(stop) = stops.get(index) {
                        stop.focus.focus(window, cx);
                        stop.anchor.scroll_to(window, cx);
                    }
                }
                _ => return,
            }
            cx.stop_propagation();
        });
        let search = field("Find tasks", 1, window, cx);
        cx.subscribe(&search, |_, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify()
            }
        })
        .detach();
        cx.on_release(|this, _| {
            this.journal_valid
                .store(false, std::sync::atomic::Ordering::Release)
        })
        .detach();
        let board = cx.weak_entity();
        cx.defer(move |cx| {
            board
                .update(cx, |this, cx| this.load_journal(false, cx))
                .log_err()
                .unwrap_or_default()
        });
        Self {
            endpoint_at_open: source
                .read(cx)
                .working_selection(cx)
                .and_then(|selection| source.read(cx).endpoint(&selection, cx).log_err()),
            receipt_store: None,
            saved_operations: Vec::new(),
            journal_result: None,
            journal_valid: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            git: None,
            git_in_flight: false,
            contexts: Default::default(),
            inbox: None,
            collaboration: None,
            bookmarks: source.read(cx).bookmarks.clone(),
            chats: HashMap::default(),
            queues: Default::default(),
            overview: false,
            source,
            session,
            root,
            route: Route::default(),
            project_filter: None,
            search,
            title: field("Task title", 1, window, cx),
            prompt: field("Task instructions", 3, window, cx),
            archive: false,
            editing: false,
            chosen_agent: None,
            selected: None,
            action: Action::Start,
            known: HashMap::new(),
            drafts: HashMap::new(),
            confirmation: None,
            message: None,
            busy: false,
            comparison: None,
            fields: FIELDS.map(|name| field(name, 1, window, cx)),
            options_open: false,
            recovery: None,
            #[cfg(all(unix, feature = "context-queue-test"))]
            queued_selection: None,
            manual_start: None,
            filter: 0,
            copies: vec![],
            _keys: cx.intercept_keystrokes(listener),
        }
    }

    fn snapshot(&self, cx: &App) -> Option<Arc<Snapshot>> {
        let snapshot = self.source.read(cx).current(cx).ok()?;
        (snapshot.session_id == self.session && snapshot.writable).then_some(snapshot)
    }
    fn card<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a Card> {
        let (id, revision) = self.selected.as_ref()?;
        snapshot
            .view
            .tasks
            .iter()
            .find(|card| card.task_id == *id && card.revision.0 == revision.0)
    }
    fn clean_chat_form(&self, card: &Card, old: Counter, cx: &App) -> bool {
        !self.drafts.contains_key(&Some(card.task_id.clone()))
            && self.title.read(cx).text(cx) == card.title
            && matches!(self.action, Action::Start | Action::Resume)
            && {
                let base = Fields::for_revision(self.known.get(&card.task_id), old);
                let prompt = if self.action == Action::Start {
                    base.and_then(|fields| fields.prompt.as_deref())
                        .unwrap_or_default()
                } else {
                    ""
                };
                self.prompt.read(cx).text(cx) == prompt
                    && self.values(cx)
                        == base
                            .and_then(|fields| fields.options.clone())
                            .unwrap_or_default()
            }
    }
    fn visible<'a>(&self, snapshot: &'a Snapshot, cx: &App) -> Vec<&'a Card> {
        let view = &snapshot.view;
        if let Some(filter) = &self.project_filter
            && !snapshot
                .project
                .actual_root
                .to_lowercase()
                .contains(&filter.read(cx).text(cx).trim().to_lowercase())
        {
            return Vec::new();
        }
        ordered(&view.tasks, self.archive, &self.search.read(cx).text(cx))
            .into_iter()
            .filter(|card| {
                let id = &card.task_id;
                let active = view.active.iter().any(|entry| &entry.task_id == id);
                let latest = view
                    .results
                    .iter()
                    .filter(|entry| &entry.task_id == id)
                    .max_by_key(|entry| entry.run);
                match self.filter {
                    1 => active,
                    2 => view.pending.iter().any(|entry| &entry.task_id == id),
                    3 => view.queue.iter().any(|entry| &entry.task_id == id),
                    4 => {
                        !active
                            && !view.queue.iter().any(|entry| &entry.task_id == id)
                            && latest.is_some_and(|entry| super::alerts::ready(card, entry.state))
                    }
                    5 => latest.is_none(),
                    6 => latest.is_some() && !active,
                    _ => true,
                }
            })
            .collect()
    }

    fn save_form(&mut self, text: String, options: [String; 3], cx: &App) {
        let key = self.selected.as_ref().map(|(id, _)| id.clone());
        let revision = self.selected.as_ref().map(|(_, revision)| *revision);
        let title = self.title.read(cx).text(cx);
        // Escape during receipt recovery must preserve the identity of an unchanged submission.
        if self.drafts.get(&key).is_some_and(|draft| {
            draft.revision.map(|value| value.0) == revision.map(|value| value.0)
                && draft.action == self.action
                && draft.text == text
                && draft.options == options
                && draft.title == title
        }) {
            return;
        }
        self.drafts.insert(
            key,
            Arc::new(Draft {
                title,
                text,
                action: self.action,
                revision,
                options,
            }),
        );
    }

    fn accept_edit(&mut self, edit: &Edit, revision: Counter, cx: &App) {
        let id = &edit.task_id;
        let Some((version, base)) = self.known.get_mut(id) else {
            return;
        };
        // A receipt describes the submitted revision, even if another client has since edited it.
        if version.0 != edit.expected_revision.0 {
            return;
        }
        *version = revision;
        if let Some(prompt) = &edit.prompt {
            base.prompt = Some(prompt.clone());
        }
        if let Some(options) = &edit.options {
            base.options = Some([
                options.model.clone().unwrap_or_default(),
                options.mode.clone().unwrap_or_default(),
                options.effort.clone().unwrap_or_default(),
            ]);
        }
        let key = Some(id.clone());
        if let Some(draft) = self.drafts.get_mut(&key)
            && draft
                .revision
                .is_some_and(|old| old.0 == edit.expected_revision.0)
        {
            if draft.action == Action::Start
                && base
                    .prompt
                    .as_ref()
                    .is_none_or(|value| *value == draft.text)
                && base
                    .options
                    .as_ref()
                    .is_none_or(|value| *value == draft.options)
            {
                self.drafts.remove(&key);
            } else {
                Arc::make_mut(draft).revision = Some(revision);
            }
        }
        if let Some((task, version)) = self.selected.as_mut()
            && task == id
            && version.0 == edit.expected_revision.0
        {
            *version = revision;
            if let Some(prompt) = &edit.prompt {
                self.contexts
                    .saved_instructions(self.prompt.read(cx).text(cx) == *prompt);
            }
        }
    }

    fn complete_submission(
        &mut self,
        command: &Command,
        previous: Option<&Arc<Draft>>,
        text: &str,
        cx: &App,
    ) {
        let step = match command {
            Command::Retry(step) => Some((
                &step.task_id,
                step.expected_revision,
                Action::Retry(step.run),
            )),
            Command::Resume(step) => Some((&step.task_id, step.expected_revision, Action::Resume)),
            _ => None,
        };
        let key = if let Some((id, revision, action)) = step {
            if self.editing
                && self
                    .selected
                    .as_ref()
                    .is_some_and(|(selected, version)| selected == id && version.0 == revision.0)
                && self.action == action
                && self.prompt.read(cx).text(cx) == text
            {
                self.editing = false;
                self.selected = None;
                self.confirmation = None;
            }
            if self
                .known
                .get(id)
                .is_some_and(|(version, _)| version.0 == revision.0)
            {
                self.known.remove(id);
            }

            if !previous.is_some_and(|draft| {
                draft
                    .revision
                    .is_some_and(|version| version.0 == revision.0)
                    && draft.action == action
                    && draft.text == text
            }) {
                return;
            }
            Some(id.clone())
        } else {
            match command {
                Command::Create(_) => None,

                _ => return,
            }
        };
        if let Some(previous) = previous
            && self
                .drafts
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, previous))
        {
            self.drafts.remove(&key);
        }
    }

    fn unsaved_task(&self, card: &Card, cx: &App) -> Option<&'static str> {
        if !self.editing {
            return self
                .drafts
                .contains_key(&Some(card.task_id.clone()))
                .then_some("Open the task and save the draft first");
        }
        let (_, base) = self.known.get(&card.task_id)?;
        if self.action == Action::Start
            && base
                .prompt
                .as_ref()
                .is_some_and(|saved| *saved != self.prompt.read(cx).text(cx))
        {
            return Some("Save instructions first");
        }
        if base
            .options
            .as_ref()
            .is_some_and(|saved| *saved != self.values(cx))
        {
            return Some("Save task options first");
        }
        None
    }

    fn values(&self, cx: &App) -> [String; 3] {
        self.fields
            .each_ref()
            .map(|editor| editor.read(cx).text(cx))
    }

    pub(super) fn open_ci(
        &mut self,
        draft: &agent_hub::client::automation::Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy
            || self.editing
            || self.git.is_some()
            || self.contexts.choice.is_some()
            || self.drafts.contains_key(&None)
        {
            return false;
        }
        let Some(snapshot) = self.snapshot(cx) else {
            return false;
        };
        self.open(None, &snapshot, window, cx);
        self.title.update(cx, |editor, cx| {
            editor.set_text(format!("CI · {}", draft.sha), window, cx)
        });
        self.prompt.update(cx, |editor, cx| {
            editor.set_text(draft.prompt.clone(), window, cx)
        });
        self.overview = false;
        cx.notify();
        true
    }
    fn open(
        &mut self,
        card: Option<&Card>,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing = true;
        self.comparison = None;
        self.options_open = false;
        let mut options = Default::default();
        self.confirmation = None;
        self.selected = card.map(|card| (card.task_id.clone(), card.revision));
        let id = card.map(|card| card.task_id.clone());
        let mut title = card.map_or_else(String::new, |card| card.title.clone());
        let mut prompt = String::new();
        self.action = Action::Start;
        if let Some(card) = card {
            if snapshot
                .view
                .results
                .iter()
                .any(|attempt| attempt.task_id == card.task_id)
            {
                self.action = Action::Resume;
            }
            if let Some(base) = Fields::for_revision(self.known.get(&card.task_id), card.revision) {
                if self.action == Action::Start {
                    prompt = base.prompt.clone().unwrap_or_default();
                }
                options = base.options.clone().unwrap_or_default();
            }
        }
        let draft = match (&id, &self.contexts.choice) {
            (None, Some(choice)) => self.contexts.target_draft(choice),
            _ => self.drafts.get(&id),
        };
        if let Some(draft) = draft {
            title = draft.title.clone();
            prompt = draft.text.clone();
            self.action = draft.action;
            options = draft.options.clone();
            self.selected = id.zip(draft.revision);
        }
        self.fields = FIELDS.map(|name| field(name, 1, window, cx));
        for (editor, value) in self.fields.iter().zip(options) {
            editor.update(cx, |editor, cx| editor.set_text(value, window, cx));
        }
        self.title = field("Task title", 1, window, cx);
        self.prompt = field(
            if self.action == Action::Start {
                "Task instructions"
            } else {
                "Step instructions"
            },
            3,
            window,
            cx,
        );
        self.title
            .update(cx, |editor, cx| editor.set_text(title, window, cx));
        self.prompt
            .update(cx, |editor, cx| editor.set_text(prompt, window, cx));
        for editor in [&self.title, &self.prompt].into_iter().chain(&self.fields) {
            cx.subscribe(editor, |this, _, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.confirmation = None;
                    this.message = None;
                    cx.notify();
                }
            })
            .detach();
        }
        if card.is_none() {
            self.title.focus_handle(cx).focus(window, cx)
        } else if self.show_prompt(snapshot) {
            self.prompt.focus_handle(cx).focus(window, cx)
        } else {
            self.root.focus(window, cx)
        }
        self.route.scroll.set_offset(Default::default());
    }

    fn show_prompt(&self, snapshot: &Snapshot) -> bool {
        if self.selected.is_none() {
            return true;
        }
        let Some(card) = self.card(snapshot) else {
            return false;
        };
        let count = attempt_count(snapshot, card);
        if count > 0 {
            return count < 32
                && self.action != Action::Start
                && self.action.can_preview(snapshot, card);
        }
        allowed(card, "tasks.edit")
            && self
                .known
                .get(&card.task_id)
                .is_some_and(|(revision, base)| {
                    revision.0 == card.revision.0 && base.prompt.is_some()
                })
    }

    fn notify_stale_choice(&mut self, cx: &mut Context<Self>) {
        self.message = Some("Context changed. Review again");
        cx.notify();
    }

    fn details(
        &mut self,
        card: &Card,
        snapshot: Arc<Snapshot>,
        compare: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.source.read(cx).session.as_ref() else {
            return;
        };
        let id = card.task_id.clone();
        let revision = card.revision;
        let choice = self.contexts.choice.take();
        let future = session.submit(
            snapshot.clone(),
            Command::Get(GetTask {
                project_id: snapshot.view.project_id.clone(),
                task_id: id.clone(),
            }),
        );
        self.busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.message = match result {
                    Ok(Response::Details(reply))
                        if reply.project_id.0 == snapshot.view.project_id.0
                            && reply.task.task_id == id
                            && reply.task.revision.0 == revision.0
                            && allowed(&reply.task, "tasks.edit") =>
                    {
                        if let Some(now) = this.snapshot(cx)
                            && let Some(card) = now.view.tasks.iter().find(|card| {
                                card.task_id == id
                                    && card.revision.0 == revision.0
                                    && allowed(card, "tasks.edit")
                            })
                        {
                            let fields = Fields::from_reply(reply);
                            if compare {
                                this.comparison = Some((revision, fields));
                            } else {
                                this.known.insert(id, (revision, fields));
                                let action = this.action;
                                this.open(Some(card), &now, window, cx);
                                if let Some(choice) = choice {
                                    if !this.target_current(&choice, &now, cx) {
                                        return this.notify_stale_choice(cx);
                                    }
                                    if now.configured_context {
                                        this.contexts.choice = Some(choice);
                                        cx.notify();
                                    } else {
                                        this.attach_selection(choice.intent, window, cx);
                                    }
                                    return;
                                }
                                if matches!(action, Action::Retry(_)) {
                                    this.action = action;
                                }
                            }
                            None
                        } else {
                            Some(reason(Kind::StaleRevision))
                        }
                    }
                    Err(kind) => Some(reason(kind)),
                    _ => Some("Task action unavailable"),
                };
                cx.notify()
            })
            .log_err();
        })
        .detach();
    }

    fn submit(
        &mut self,
        control: Control,
        snapshot: Arc<Snapshot>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let text = self.prompt.read(cx).text(cx);
        let title = self.title.read(cx).text(cx);
        let project_id = snapshot.view.project_id.clone();
        let operation_id = OperationId(Uuid::new_v4());
        let card = self.card(&snapshot);
        let action = self.action;
        let mut preview = None;
        let command = match control {
            Control::Copies => Command::Copies(Worktrees { project_id }),
            Control::Check => {
                let query = OperationGet {
                    project_id,
                    operation_id: self
                        .recovery
                        .as_ref()
                        .filter(|pending| pending.command.receipt_permitted(&snapshot))
                        .and_then(|pending| pending.command.operation())
                        .ok_or("Task action unavailable")?,
                };
                if self
                    .source
                    .read(cx)
                    .pending_creation
                    .as_ref()
                    .is_some_and(|pending| {
                        pending.choice.is_some()
                            && pending.command.operation_id == query.operation_id
                    })
                {
                    Command::LookupCreation(query)
                } else {
                    Command::Lookup(query)
                }
            }
            Control::SaveOptions | Control::OptionField(_) => {
                let card = card
                    .filter(|card| allowed(card, "tasks.edit"))
                    .ok_or("Task action unavailable")?;
                let [model, mode, effort] = self.values(cx);
                let Some((revision, base)) = self.known.get(&card.task_id) else {
                    return Err("Task action unavailable");
                };
                if revision.0 != card.revision.0 || base.options.is_none() {
                    return Err("Task changed. Reopen the task");
                }
                Command::Edit(Edit {
                    project_id,
                    operation_id,
                    task_id: card.task_id.clone(),
                    expected_revision: card.revision,
                    prompt: None,
                    options: Some(TaskOptions {
                        model: Some(model),
                        mode: Some(mode),
                        effort: Some(effort),
                    }),
                })
            }
            Control::Create
                if self.selected.is_none()
                    && (!snapshot.configured_context || snapshot.creation.is_some()) =>
            {
                if title.trim().is_empty() || title.len() > 256 {
                    return Err("Enter a title (up to 256 bytes)");
                }
                if text.trim().is_empty() {
                    return Err("Enter task instructions");
                }
                if text.len() > 16384 {
                    return Err("Instructions exceed 16,384 UTF-8 bytes");
                }
                if let Some(choice) = &self.contexts.choice {
                    if !self.target_current(choice, &snapshot, cx) {
                        return Err("Context changed. Review again");
                    }
                    if !crate::context::safe_text(&title) || !crate::context::safe_text(&text) {
                        return Err("Check task instructions for empty text or private data");
                    }
                }
                Command::Create(Create {
                    project_id,
                    operation_id,
                    title,
                    prompt: text,
                })
            }
            Control::Save if self.show_prompt(&snapshot) && action == Action::Start => {
                let card = card.ok_or("Task changed. Reopen the task")?;
                if text.trim().is_empty() {
                    return Err("Enter task instructions");
                }
                if text.len() > 16384 {
                    return Err("Instructions exceed 16,384 UTF-8 bytes");
                }
                Command::Edit(Edit {
                    project_id,
                    operation_id,
                    task_id: card.task_id.clone(),
                    expected_revision: card.revision,
                    prompt: Some(text),
                    options: None,
                })
            }
            Control::Preview => {
                let card = card.ok_or("Task changed. Reopen the task")?;
                if let Some(message) = self.unsaved_task(card, cx) {
                    return Err(message);
                }
                let request = action.preview(&snapshot, card, text)?;
                preview = Some(request.clone());
                Command::Preview(request)
            }
            Control::Launch => {
                let confirmation = self
                    .confirmation
                    .as_ref()
                    .filter(|plan| Arc::ptr_eq(&snapshot, &plan.snapshot) && plan.action == action)
                    .ok_or("Preview expired. Preview again")?;
                confirmation.launch(operation_id)?
            }
            _ => return Err("Task action unavailable"),
        };
        self.send_task(control, snapshot, command, preview, cx)
    }

    fn recover_creation(&mut self, snapshot: &Arc<Snapshot>, cx: &mut Context<Self>) {
        let Some(pending) = &self.source.read(cx).pending_creation else {
            return;
        };
        if !self.can_restore(pending.endpoint_at_open.as_ref(), cx)
            || pending.session == snapshot.session_id
            || !snapshot.project.confirmed
            || pending.root != snapshot.project.canonical_root
            || pending.checkout != snapshot.project.actual_root
        {
            return;
        }
        let mut command = pending.command.clone();
        command.project_id = snapshot.view.project_id.clone();
        self.source.update(cx, |source, _| {
            if let Some(pending) = &mut source.pending_creation {
                pending.session = snapshot.session_id;
            }
        });
        self.recovery = Some(Recovery {
            text: command.prompt.clone(),
            command: Command::Create(command),
            replaced: None,
            error: Kind::OutcomeUnknown,
        });
        if let Err(message) = self.submit(Control::Check, snapshot.clone(), cx) {
            self.message = Some(message);
        }
    }

    fn recover_start(&mut self, snapshot: &Arc<Snapshot>, cx: &mut Context<Self>) {
        let Some(session) = self.source.read(cx).session.as_ref() else {
            return;
        };
        let Some((task, operation_id, manual)) = session.begin_start_lookup(snapshot) else {
            return;
        };
        if manual {
            self.manual_start = Some((task, operation_id));
        } else {
            self.check_start(snapshot, task, operation_id, cx);
        }
    }

    fn check_start(
        &mut self,
        snapshot: &Arc<Snapshot>,
        task: String,
        operation_id: OperationId,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.source.read(cx).session.as_ref() else {
            return;
        };
        if !session.can_check_start(snapshot, &task, &operation_id) {
            self.message = Some("No write access");
            return;
        }
        let enqueue_revision = session.enqueue_revision(&operation_id);
        let project_id = snapshot.view.project_id.clone();
        let reply = session.submit(
            snapshot.clone(),
            Command::Lookup(OperationGet {
                project_id: project_id.clone(),
                operation_id: operation_id.clone(),
            }),
        );
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if let Ok(Response::Receipt(receipt)) = result
                    && receipt.operation_id == operation_id
                    && receipt.project_id == project_id
                    && receipt.task.task_id == task
                    && enqueue_revision.is_none_or(|revision| {
                        receipt.active.is_none()
                            && revision.checked_add(1) == Some(receipt.task.revision.0)
                    })
                {
                    this.manual_start = None;
                    this.accept_sources(&receipt);
                    if enqueue_revision.is_some() {
                        this.accept_enqueue(receipt);
                    } else {
                        this.message = Some("Run accepted");
                    }
                } else {
                    this.manual_start = Some((task, operation_id));
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn accept_enqueue(&mut self, _receipt: Receipt) {
        self.message = None;
        #[cfg(all(unix, feature = "context-queue-test"))]
        {
            self.queued_selection = Some(_receipt);
        }
    }

    fn accepts_receipt(
        &self,
        command: &Command,
        receipt: &Receipt,
        snapshot: &Snapshot,
        cx: &App,
    ) -> bool {
        if !command.confirms(receipt, &snapshot.view.project_id) {
            return false;
        }
        let Command::Create(created) = command else {
            return true;
        };
        let Some(pending) = &self.source.read(cx).pending_creation else {
            return false;
        };
        // A subscription event for this creation may arrive before the receipt.
        pending.session == snapshot.session_id
            && pending.command.operation_id == created.operation_id
            && !pending.previous.contains(&receipt.task.task_id)
            && self.snapshot(cx).is_some_and(|now| {
                now.view.project_id == snapshot.view.project_id
                    && now.project.actual_root == pending.checkout
                    && now.project.canonical_root == pending.root
                    && now
                        .view
                        .tasks
                        .iter()
                        .find(|card| card.task_id == receipt.task.task_id)
                        .is_none_or(|card| {
                            card.revision.0 > receipt.task.revision.0
                                || (card.title == created.title && card.revision.0 == 1)
                        })
            })
    }

    fn send_task(
        &mut self,
        control: Control,
        snapshot: Arc<Snapshot>,
        command: Command,
        preview: Option<Preview>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let chosen = if (snapshot.creation.is_some() || snapshot.restricted_execution)
            && matches!(command, Command::Create(_))
        {
            let Some((id, backend, revision)) = &self.chosen_agent else {
                return Err("Choose an agent");
            };
            if *id != snapshot.session_id {
                return Err("Task changed. Reopen the task");
            }
            Some((backend.clone(), Counter(*revision)))
        } else {
            None
        };
        let form = self.prompt.entity_id();
        if let Command::Create(created) = &command {
            if let Some(choice) = self.contexts.choice.clone() {
                self.contexts.save_target(
                    choice,
                    Some(Arc::new(Draft {
                        title: created.title.clone(),
                        text: created.prompt.clone(),
                        action: self.action,
                        revision: None,
                        options: self.values(cx),
                    })),
                );
            }
            self.source.update(cx, |source, _| {
                source.pending_creation = Some(PendingCreation {
                    endpoint_at_open: self.endpoint_at_open.clone(),
                    command: created.clone(),
                    session: snapshot.session_id,
                    root: snapshot.project.canonical_root.clone(),
                    checkout: snapshot.project.actual_root.clone(),
                    previous: snapshot
                        .view
                        .tasks
                        .iter()
                        .map(|card| card.task_id.clone())
                        .collect(),
                    choice: self.contexts.choice.clone(),
                });
            });
        }
        let action = self.action;
        let submitted = self.selected.as_ref().map(|(id, _)| id.clone());
        let options = self.values(cx);
        let text = self.prompt.read(cx).text(cx);
        if matches!(
            command,
            Command::Edit(_) | Command::Retry(_) | Command::Resume(_)
        ) {
            self.save_form(text.clone(), options, cx);
        }
        let replaced = if matches!(command, Command::Create(_)) && self.contexts.choice.is_some() {
            None
        } else {
            self.drafts.get(&submitted).cloned()
        };
        let future = self
            .source
            .read(cx)
            .session
            .as_ref()
            .ok_or("No write access")?
            .submit_selected(
                snapshot.clone(),
                match &command {
                    Command::Create(create) if self.contexts.choice.is_some() => {
                        Command::CreateFromEditor(create.clone())
                    }
                    _ => command.clone(),
                },
                chosen,
            );
        self.confirmation = None;
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = future.await;
            if this
                .update(cx, |this, cx| {
                    this.busy = false;
                    // A later receipt lookup has no ownership of the currently open form.
                    if let Command::QueueSelection(request) = &command
                        && (matches!(&result, Ok(Response::Receipt(receipt))
                            if command.confirms(receipt, &snapshot.view.project_id))
                            || matches!(&result, Err(Kind::OutcomeUnknown)))
                        && this.contexts.open
                        && this.prompt.entity_id() == form
                        && this.selected.as_ref().is_some_and(|(task, revision)| {
                            task == &request.enqueue.task_id
                                && revision.0 == request.enqueue.expected_revision.0
                        })
                    {
                        this.contexts.open = false;
                        this.confirmation = None;
                        this.editing = false;
                        this.selected = None;
                        this.known.remove(&request.enqueue.task_id);
                    }
                    let newer_creation = |receipt: &Receipt| {
                        this.snapshot(cx).is_some_and(|now| now.view.tasks.iter().any(|card| {
                            card.task_id == receipt.task.task_id && card.revision.0 > receipt.task.revision.0
                        }))
                    };
                    let advanced = matches!(&result, Ok(Response::Receipt(receipt)) if newer_creation(receipt));
                    this.message = match result {
                        Ok(Response::Plan(plan, execution)) => {
                            if let Some(request) = preview
                                && plan.revision.map(|value| value.0)
                                    == Some(request.expected_revision.0)
                                && !plan.preview_id.is_empty()
                                && this
                                    .snapshot(cx)
                                    .is_some_and(|now| Arc::ptr_eq(&now, &snapshot))
                                && this.prompt.read(cx).text(cx) == text
                            {
                                this.confirmation = Some(Confirmation {
                                    execution,
                                    snapshot,
                                    request,
                                    plan,
                                    action,
                                });
                                None
                            } else {
                                Some("Preview expired. Preview again")
                            }
                        }
                        Ok(Response::Copies(reply))
                            if reply.project_id.0 == snapshot.view.project_id.0 =>
                        {
                            this.copies = reply
                                .worktrees
                                .into_iter()
                                .filter(|copy| {
                                    copy.confirmed
                                        && copy.project_id.0 == snapshot.view.project_id.0
                                        && copy.repository_id == snapshot.project.repository_id
                                        && copy.canonical_root == snapshot.project.canonical_root
                                })
                                .filter_map(|copy| {
                                    if !this.source.read(cx).project.read(cx).is_local(){return Some((copy.actual_root,None));}
let root = std::path::Path::new(&copy.actual_root);
                                    let directory =
                                        agent_hub::memory::Directory::capture(root).log_err()?;
                                    Some((copy.actual_root, Some(directory)))
                                })
                                .collect();
                            this.copies.is_empty().then_some("No working copies")
                        }
                        Ok(Response::Receipt(receipt))
                            if matches!(command, Command::Edit(_) | Command::Create(_))
                                && !this.accepts_receipt(&command, &receipt, &snapshot, cx) =>
                        {
                            this.recovery = Some(Recovery {
                                replaced,
                                command,
                                text,
                                error: Kind::OutcomeUnknown,
                            });
                            Some(reason(Kind::OutcomeUnknown))
                        }
                        Ok(Response::Receipt(receipt)) if control == Control::Check => {
                            if this
                                .recovery
                                .as_ref()
                                .is_some_and(|pending| pending.error == Kind::OperationConflict)
                            {
                                Some("Receipt belongs to another operation")
                            } else if this.recovery.as_ref().is_some_and(|pending| {
                                this.accepts_receipt(&pending.command, &receipt, &snapshot, cx)
                            }) {
                                if let Some(pending) = this.recovery.as_ref()
                                    && matches!(
                                        pending.command,
                                        Command::Stop(_)
                                            | Command::Archive(_)
                                            | Command::MessagesEdit(_)
                                            | Command::MessagesEnqueue(_)
                                            | Command::MessagesResume(_)
                                            | Command::QueueEnqueue(_)
                                            | Command::QueueResume(_)
                                            | Command::QueueDequeue(_)
                                            | Command::MessagesMove(_)
                                            | Command::MessagesRemove(_)
                                    )
                                {
                                    this.queue_receipt(
                                        &pending.command.clone(),
                                        &pending.text.clone(),
                                        cx,
                                    );
                                }
                                let receipt_creation = this.recovery.as_ref().is_some_and(|pending| matches!(pending.command, Command::Create(_)));
                                if let Some(pending) = this.recovery.take() {
                                    this.complete_submission(
                                        &pending.command,
                                        pending.replaced.as_ref(),
                                        &pending.text,
                                        cx,
                                    );
                                    if let Command::Edit(edit) = &pending.command {
                                        this.accept_edit(edit, receipt.task.revision, cx);
                                    }
                                    if let Command::Create(created) = pending.command {
                                        let attached = this.bind_created(
                                            &created,
                                            &receipt.task,
                                            &snapshot,
                                            cx,
                                        );
                                        if this.editing
                                            && this.selected.is_none()
                                            && this.title.read(cx).text(cx) == created.title
                                            && this.prompt.read(cx).text(cx) == created.prompt
                                        {
                                            if attached && !advanced {
                                                let card = receipt.task;
                                                this.selected =
                                                    Some((card.task_id.clone(), card.revision));
                                                this.known.insert(
                                                    card.task_id,
                                                    (
                                                        card.revision,
                                                        Fields {
                                                            prompt: Some(created.prompt),
                                                            options: None,
                                                        },
                                                    ),
                                                );
                                            } else {
                                                this.editing = false;
                                            }
                                        }
                                    }
                                }
                                Some(if advanced && receipt_creation {
                                    "Task changed. Reopen the task"
                                } else {
                                    "Receipt found"
                                })
                            } else if this.recovery.as_ref().is_some_and(|pending| {
                                matches!(pending.command, Command::Archive(_))
                            }) {
                                Some(UNVERIFIED_ARCHIVE)
                            } else {
                                Some(reason(Kind::OperationConflict))
                            }
                        }
                        Ok(Response::Receipt(receipt))
                            if matches!(
                                command,
                                Command::StartSelection(_)
                                    | Command::QueueSelection(_)
                                    | Command::Retry(_)
                                    | Command::Resume(_)
                            ) && !command.confirms(&receipt, &snapshot.view.project_id) =>
                        {
                            this.recovery = Some(Recovery {
                                replaced,
                                command,
                                text,
                                error: Kind::OperationConflict,
                            });
                            Some(reason(Kind::OperationConflict))
                        }
                        Ok(Response::Receipt(receipt)) => {
                            this.accept_sources(&receipt);
                            if matches!(command, Command::QueueSelection(_)) {
                                this.accept_enqueue(receipt);
                                cx.notify();
                                return;
                            }
                            let card = receipt.task;
                            if submitted.as_ref().is_some_and(|id| id != &card.task_id)
                                || submitted.as_ref() != this.selected.as_ref().map(|(id, _)| id)
                            {
                                this.message = Some("Receipt belongs to another operation");
                                cx.notify();
                                return;
                            }
                            this.complete_submission(&command, replaced.as_ref(), &text, cx);
                            if matches!(command, Command::Retry(_) | Command::Resume(_)) {
                                this.message = Some("Run accepted");
                                cx.notify();
                                return;
                            }
                            if let Command::Edit(edit) = &command {
                                this.accept_edit(edit, card.revision, cx);
                                Some("Task updated")
                            } else if control == Control::Launch {
                                this.contexts.open = false;
                                this.editing = false;
                                this.selected = None;
                                this.known.remove(&card.task_id);
                                Some("Run accepted")
                            } else {
                                if let Command::Create(created) = &command {
                                    this.bind_created(created, &card, &snapshot, cx);
                                    if advanced {
                                        this.editing = false;
                                        this.message = Some("Task changed. Reopen the task");
                                        cx.notify();
                                        return;
                                    }
                                }
                                this.selected = Some((card.task_id.clone(), card.revision));
                                let mut base = this
                                    .known
                                    .remove(&card.task_id)
                                    .map(|(_, base)| base)
                                    .unwrap_or_default();
                                base.prompt = Some(text);
                                this.known.insert(card.task_id, (card.revision, base));
                                Some(if control == Control::Create {
                                    "Task created"
                                } else {
                                    "Task updated"
                                })
                            }
                        }
                        Ok(_) => Some("Hub request failed"),
                        Err(kind) => {
                            if let Command::Create(created) = &command
                                && !matches!(kind, Kind::OutcomeUnknown | Kind::OperationConflict)
                            {
                                this.source.update(cx, |source, _| {
                                    if source.pending_creation.as_ref().is_some_and(|request| {
                                        request.command.operation_id == created.operation_id
                                    }) {
                                        source.pending_creation = None;
                                    }
                                });
                            }
                            if control == Control::Check
                                && let Some(pending) = this.recovery.as_mut()
                            {
                                if pending.error != Kind::OperationConflict {
                                    pending.error = kind;
                                }
                            }
                            if kind == Kind::OutcomeUnknown
                                && let Command::QueueSelection(request) = &command
                            {
                                this.manual_start = Some((
                                    request.enqueue.task_id.clone(),
                                    request.enqueue.operation_id.clone(),
                                ));
                                this.message = None;
                                cx.notify();
                                return;
                            }
                            if matches!(kind, Kind::OutcomeUnknown | Kind::OperationConflict)
                                && command.operation().is_some()
                            {
                                this.recovery = Some(Recovery {
                                    replaced,
                                    command,
                                    text,
                                    error: kind,
                                });
                            }
                            if kind == Kind::Unsupported && matches!(control, Control::SaveOptions | Control::OptionField(_)) && snapshot.configured_context {
                                Some("Cannot verify task options. Check the agent and model. Leave mode and effort empty.")
                            } else {
                                Some(reason(kind))
                            }
                        }
                    };
                    cx.notify()
                })
                .is_err()
            {
                return;
            }
        })
        .detach();
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SelectionAction {
    Add,
    Explain,
    FindErrors,
    Refactor,
    Test,
    Document,
    Review,
}

impl Board {
    pub(super) fn attach_selection(
        &mut self,
        intent: SelectionAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.source.read(cx).project.read(cx).is_local() {
            self.message = Some(
                "Local Git actions and editor context are unavailable over SSH. Enter the instructions directly in the remote task.",
            );
            cx.notify();
            return;
        }
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        if !self.editing
            && !self.busy
            && !self.contexts.open
            && self.inbox.is_none()
            && !self.queues.open
            && self.recovery.is_none()
            && self.manual_start.is_none()
            && (snapshot.context || snapshot.configured_context)
            && (intent != SelectionAction::Add || snapshot.configured_context)
        {
            self.message = self.choose_target(&snapshot, intent, cx).err();
            self.root.focus(window, cx);
            self.route.scroll.set_offset(Default::default());
            cx.notify();
            return;
        }
        if self.busy
            || self.inbox.is_some()
            || self.queues.open
            || !self.card(&snapshot).is_some_and(|card| {
                self.context_available(&snapshot, card, cx)
                    || (intent == SelectionAction::Add
                        && self.editing_instructions(&snapshot, card))
            })
        {
            self.message = self
                .card(&snapshot)
                .and_then(|card| self.unsaved_task(card, cx))
                .or(Some("Select a planned task in Agent Hub first"));
        } else {
            let action = if intent != SelectionAction::Add {
                context_preview::ButtonAction::Suggest(intent)
            } else if self.contexts.open {
                context_preview::ButtonAction::AddSelection
            } else {
                context_preview::ButtonAction::OpenSelection
            };
            self.activate(Control::Context(action), window, cx);
        }
        cx.notify();
    }
}

#[cfg(any(
    test,
    any(all(target_os = "linux", target_arch = "x86_64"), target_os = "macos")
))]
fn confirmed_remote_copy(project: &Resolved, reply: &WorktreesReply, path: &str) -> bool {
    let mut matching = reply
        .worktrees
        .iter()
        .filter(|copy| copy.actual_root == path);
    project.confirmed
        && reply.project_id == project.project_id
        && matching.next().is_some_and(|copy| {
            copy.confirmed
                && copy.project_id == project.project_id
                && copy.repository_id == project.repository_id
                && copy.canonical_root == project.canonical_root
        })
        && matching.next().is_none()
}

#[test]
fn remote_copy_must_still_be_registered_on_click() {
    let project = Resolved {
        project_id: ProjectId("p".into()),
        repository_id: "a".into(),
        canonical_root: "/work/project".into(),
        actual_root: "/work/project".into(),
        confirmed: true,
    };
    let path = "/work/isolated";
    let mut copy = project.clone();
    copy.actual_root = path.into();
    let mut reply = WorktreesReply {
        project_id: project.project_id.clone(),
        worktrees: vec![copy.clone()],
    };
    assert!(confirmed_remote_copy(&project, &reply, path));
    reply.worktrees.clear();
    assert!(!confirmed_remote_copy(&project, &reply, path));
    copy.repository_id = "other".into();
    reply.worktrees.push(copy);
    assert!(!confirmed_remote_copy(&project, &reply, path));
}

impl Board {
    fn load_journal(&mut self, include_current: bool, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        let Some(endpoint) = self.working_endpoint(cx) else {
            return;
        };
        let Some(welcome) = self
            .source
            .read(cx)
            .session
            .as_ref()
            .and_then(|session| session.state().welcome)
        else {
            return;
        };
        let root = std::path::PathBuf::from(&snapshot.project.canonical_root);
        let job = cx.background_spawn(async move {
            let store = journal::Store::open(&endpoint, &root, &welcome)?;
            let records = if include_current {
                store.entries()?
            } else {
                store.unfinished()?
            };
            anyhow::Ok((store, records))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                if this.snapshot(cx).is_none() || !this.journal_valid.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                match result {
                    Ok((store, records)) => {
                        this.receipt_store = Some(store);
                        this.saved_operations = records;
                        if include_current && this.saved_operations.is_empty() {
                            this.message = Some("No unfinished operations");
                        }
                    }
                    Err(_) => {
                        this.message = Some("Cannot read the operation journal. Check the profile and file permissions.");
                    }
                }
                cx.notify();
            }).log_err();
        }).detach();
    }

    fn check_saved(&mut self, id: Uuid, finish: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        let Some(store) = self.receipt_store.clone() else {
            return;
        };
        let Some(record) = self.saved_operations.iter().find(|r| r.id == id).cloned() else {
            return;
        };
        let Some(endpoint) = self.working_endpoint(cx) else {
            return;
        };
        let root = std::path::PathBuf::from(&snapshot.project.canonical_root);
        let valid = self.journal_valid.clone();
        let job = cx.background_spawn(async move {
            if finish {
                anyhow::ensure!(
                    valid.load(std::sync::atomic::Ordering::Acquire),
                    "Access changed"
                );
                store.remove(&record)?;
                Ok(None)
            } else {
                store.check(&endpoint, &root, &record, &valid).map(Some)
            }
        });
        self.busy = true;
        self.journal_result = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = job.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if this.snapshot(cx).is_none()
                    || !this.journal_valid.load(std::sync::atomic::Ordering::Acquire)
                {
                    return;
                }
                let verified=matches!(&outcome,Ok(Some(_)));
                let message = match outcome {
                    Ok(None) => {
                        this.saved_operations.retain(|entry| entry.id != id);
                        cx.notify();
                        return;
                    }
                    Ok(Some(journal::Outcome::Confirmed)) => {
                        "Original receipt verified. No action was repeated."
                    }
                    Ok(Some(journal::Outcome::PublicationFailed)) => "At least one selected comment failed. Check published links before selecting unsent comments.",
                    Ok(Some(journal::Outcome::Accepted)) => {
                        "Publication accepted. Delivery is uncertain. Check GitLab manually."
                    }
                    Ok(Some(journal::Outcome::Draft(draft))) => {
                        if this.open_ci(&draft, window, cx) {
                            "CI draft recovered. Save it separately."
                        } else {
                            "Close the current form and check the receipt again."
                        }
                    }
                    Err(_) => {
                        "Receipt not verified. Check access and the original result manually. Do not retry the action."
                    }
                };
                this.journal_result = Some((id, verified, message));
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
}
impl Form<Control> for Board {
    fn activate(&mut self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        if self.busy
            && !matches!(
                control,
                Control::Context(context_preview::ButtonAction::Back)
            )
        {
            return;
        }
        if matches!(control, Control::ListSaved) {
            self.message = None;
            self.journal_result = None;
            self.load_journal(true, cx);
            return;
        }
        if let Control::CheckSaved(id) | Control::FinishSaved(id) = control {
            self.check_saved(id, matches!(control, Control::FinishSaved(_)), window, cx);
            return;
        }
        if let Control::Context(context_preview::ButtonAction::RepeatTests(operation, index)) =
            control
        {
            self.repeat_selected(operation, index, &snapshot, window, cx);
            return;
        }
        self.message = None;
        if let Control::RunCheck(path) = control {
            self.check_script(path, window, cx);
            return;
        }
        if let Control::Git(action) = control {
            self.git_action(action, &snapshot, window, cx);
            return;
        }
        if self.git.is_some() {
            return;
        }
        match control {
            Control::Collaborate(action) => self.collaborate(action, &snapshot, window, cx),
            Control::Context(action) => {
                if let Err(message) = self.context_action(action, snapshot, window, cx) {
                    self.message = Some(message);
                }
            }
            Control::DesktopSettings(_) => {
                window.dispatch_action(
                    Box::new(zed_actions::OpenSettingsAt {
                        path: "agent_hub".into(),
                        target: Some(zed_actions::OpenSettingsAtTarget::User),
                    }),
                    cx,
                );
            }
            Control::Decision(action) => {
                if let Err(message) = self.decision(action, snapshot, window, cx) {
                    self.message = Some(message)
                }
            }
            Control::Queue(action) => {
                if let Err(message) = self.queue_action(action, snapshot, window, cx) {
                    self.message = Some(message);
                }
            }
            Control::DiscardDraft => {
                if let Some(card) = self.card(&snapshot)
                    && attempt_count(&snapshot, card) >= 32
                {
                    self.drafts.remove(&Some(card.task_id.clone()));
                    self.prompt = field("Step instructions", 3, window, cx);
                    self.root.focus(window, cx);
                }
            }
            Control::CopyDraft => cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                self.prompt.read(cx).text(cx),
            )),
            Control::ProjectFilter => {
                if self.project_filter.take().is_none() {
                    let filter = field("Project filter", 1, window, cx);
                    cx.subscribe(&filter, |_, _, event, cx| {
                        if matches!(event, EditorEvent::BufferEdited) {
                            cx.notify()
                        }
                    })
                    .detach();
                    filter.focus_handle(cx).focus(window, cx);
                    self.project_filter = Some(filter);
                }
            }
            Control::ChooseAgent(backend, revision) => {
                self.chosen_agent = Some((snapshot.session_id, backend, revision))
            }
            Control::Archive => self.archive = !self.archive,
            Control::CancelTarget => self.contexts.choice = None,
            Control::New => {
                self.chosen_agent = None;
                let instruction = if let Some(choice) = &self.contexts.choice {
                    if !self.target_current(choice, &snapshot, cx) {
                        return self.notify_stale_choice(cx);
                    }
                    choice.intent.instruction()
                } else {
                    None
                };
                self.open(None, &snapshot, window, cx);
                if let Some(instruction) = instruction
                    && !self
                        .contexts
                        .choice
                        .as_ref()
                        .is_some_and(|choice| self.contexts.target_draft(choice).is_some())
                {
                    let text = UiLanguage::label(cx, instruction).to_string();
                    self.prompt
                        .update(cx, |editor, cx| editor.set_text(text, window, cx));
                }
            }
            Control::Search | Control::ProjectQuery | Control::Open(_) | Control::Step(_, _) => {
                if let Some(card) = self.visible(&snapshot, cx).into_iter().find(|card| {
                    (can_open_card(
                        card,
                        snapshot.configured_context || snapshot.native_execution.second_opinion,
                    ) || can_request_git(&snapshot, card))
                        && match &control {
                            Control::Open(id) | Control::Step(id, _) => card.task_id == *id,
                            _ => true,
                        }
                }) {
                    if let Control::Step(_, run) = control {
                        if !Action::Retry(run).can_preview(&snapshot, card)
                            || attempt_count(&snapshot, card) >= 32
                            || !snapshot
                                .view
                                .results
                                .iter()
                                .any(|entry| entry.task_id == card.task_id && entry.run == run)
                        {
                            return;
                        }
                    }
                    if self.contexts.choice.is_some()
                        && ((!can_request_git(&snapshot, card)
                            && (!allowed(card, "tasks.edit") || !allowed(card, "tasks.preview")))
                            || attempt_count(&snapshot, card) != 0
                            || self.drafts.contains_key(&Some(card.task_id.clone()))
                            || card.archived)
                    {
                        self.message = Some("Select a planned task in Agent Hub first");
                        cx.notify();
                        return;
                    }
                    self.open(Some(card), &snapshot, window, cx);
                    if let Control::Step(_, run) = control
                        && self.card(&snapshot).is_some()
                    {
                        self.action = Action::Retry(run);
                    }
                    if allowed(card, "tasks.edit")
                        && !self.drafts.contains_key(&Some(card.task_id.clone()))
                    {
                        self.details(card, snapshot.clone(), false, window, cx);
                    }
                }
            }
            Control::Options => self.options_open = !self.options_open,
            Control::Filter => self.filter = (self.filter + 1) % FILTERS.len(),
            Control::CheckStart => {
                if let Some((task, operation)) = self.manual_start.clone() {
                    self.check_start(&snapshot, task, operation, cx);
                }
            }
            Control::Finish | Control::FinishStart => {
                if control == Control::Finish
                    && self
                        .recovery
                        .as_ref()
                        .is_some_and(|pending| matches!(pending.command, Command::Create(_)))
                {
                    self.source
                        .update(cx, |source, _| source.pending_creation = None);
                    self.contexts.choice = None;
                }
                let operation = if control == Control::FinishStart {
                    self.manual_start.take().map(|(_, operation)| operation)
                } else {
                    self.recovery
                        .take()
                        .and_then(|pending| pending.command.operation())
                };
                if let Some(operation) = operation
                    && let Some(session) = &self.source.read(cx).session
                {
                    session.finish_start_lookup(&operation);
                }
            }
            Control::Visit(path) => {
                if !self.source.read(cx).project.read(cx).is_local() {
                    const UNAVAILABLE: &str = "The remote working copy is no longer confirmed. Check SSH access and refresh Working copies.";
                    self.message = Some(UNAVAILABLE);
                    #[cfg(any(
                        all(target_os = "linux", target_arch = "x86_64"),
                        target_os = "macos"
                    ))]
                    if self
                        .copies
                        .iter()
                        .any(|(candidate, pin)| candidate == &path && pin.is_none())
                        && let Some(session) = &self.source.read(cx).session
                    {
                        let check = session.submit(
                            snapshot.clone(),
                            Command::Copies(Worktrees {
                                project_id: snapshot.project.project_id.clone(),
                            }),
                        );
                        self.busy = true;
                        self.message = None;
                        cx.spawn_in(window, async move |this, cx| {
                            let reply = check.await;
                            let result = async {
                                let opening = this.update_in(cx, |this, window, cx| {
                                    let Some(current) = this.snapshot(cx) else {
                                        anyhow::bail!("Disconnected")
                                    };
                                    let Ok(Response::Copies(reply)) = reply else {
                                        anyhow::bail!("Cannot verify worktrees")
                                    };
                                    anyhow::ensure!(
                                        current.session_id == snapshot.session_id
                                            && current.project.project_id
                                                == snapshot.project.project_id
                                            && confirmed_remote_copy(
                                                &current.project,
                                                &reply,
                                                &path
                                            ),
                                        "Unregistered worktree"
                                    );
                                    Subscription::visit_remote(
                                        &this.source,
                                        vec![path.into()],
                                        window,
                                        cx,
                                    )
                                })??;
                                opening.await
                            }
                            .await;
                            this.update(cx, |this, cx| {
                                this.busy = false;
                                if result.is_err() {
                                    this.copies.clear();
                                    this.message = Some(UNAVAILABLE);
                                }
                                cx.notify();
                            })
                            .log_err();
                        })
                        .detach();
                    }
                    cx.notify();
                    return;
                }
                if self.copies.iter().any(|(candidate, directory)| {
                    candidate == &path
                        && directory
                            .as_ref()
                            .is_some_and(|pin| pin.matches(std::path::Path::new(&path)))
                }) && let Ok(root) = std::fs::canonicalize(&path)
                    && root.is_dir()
                    && root == std::path::Path::new(&path)
                    && let Some(owner) = self.source.read(cx).owner.upgrade()
                {
                    let opening = workspace::open_paths(
                        &[root],
                        owner.read(cx).app_state().clone(),
                        workspace::OpenOptions {
                            open_mode: workspace::OpenMode::NewWindow,
                            add_dirs_to_sidebar: false,
                            ..Default::default()
                        },
                        cx,
                    );
                    cx.spawn(async move |this, cx| {
                        let failed = match opening.await {
                            Err(_) => true,
                            Ok(result) => result
                                .opened_items
                                .into_iter()
                                .flatten()
                                .any(|item| item.is_err()),
                        };
                        if failed {
                            this.update(cx, |this, cx| {
                                this.message = Some("Could not open working copy");
                                cx.notify()
                            })
                            .log_err();
                        }
                    })
                    .detach();
                } else {
                    self.message = Some("Could not open working copy")
                }
            }
            Control::Compare | Control::Keep | Control::Transfer | Control::Reload => {
                if let Some((id, _)) = &self.selected
                    && let Some(card) = snapshot
                        .view
                        .tasks
                        .iter()
                        .find(|card| card.task_id == *id && allowed(card, "tasks.edit"))
                {
                    if control == Control::Compare {
                        self.details(card, snapshot.clone(), true, window, cx);
                    } else if let Some((revision, base)) = self
                        .comparison
                        .take()
                        .filter(|(revision, _)| revision.0 == card.revision.0)
                    {
                        let count = attempt_count(&snapshot, card);
                        if control != Control::Reload
                            && (base.prompt.is_none() || base.options.is_none())
                        {
                            return;
                        }
                        if control == Control::Transfer {
                            if count == 0
                                || count >= 32
                                || !Action::Resume.can_preview(&snapshot, card)
                            {
                                return;
                            }
                            self.action = Action::Resume;
                            self.prompt.update(cx, |editor, cx| {
                                editor.set_placeholder_text(
                                    UiLanguage::label(cx, "Continuation instructions"),
                                    window,
                                    cx,
                                )
                            });
                        } else if control == Control::Keep
                            && self.action == Action::Start
                            && count > 0
                        {
                            return;
                        }
                        self.drafts.remove(&Some(id.clone()));
                        if control != Control::Reload {
                            let old = self.known.get(id).map(|(_, base)| base);
                            if self.action == Action::Start
                                && let Some(prompt) = base.prompt.as_ref()
                                && old
                                    .and_then(|base| base.prompt.as_ref())
                                    .is_none_or(|value| *value == self.prompt.read(cx).text(cx))
                            {
                                self.prompt.update(cx, |editor, cx| {
                                    editor.set_text(prompt.clone(), window, cx)
                                });
                            }
                            if let Some(values) = &base.options {
                                let merged = merge_options(
                                    old.and_then(|base| base.options.as_ref()),
                                    self.values(cx),
                                    values,
                                );
                                for (editor, value) in self.fields.iter().zip(merged) {
                                    editor.update(cx, |editor, cx| {
                                        editor.set_text(value, window, cx)
                                    });
                                }
                            }
                        }
                        self.known.insert(id.clone(), (revision, base));
                        if control == Control::Reload {
                            self.open(Some(card), &snapshot, window, cx);
                        } else {
                            self.selected = Some((card.task_id.clone(), revision));
                            if control == Control::Transfer && self.show_prompt(&snapshot) {
                                self.prompt.focus_handle(cx).focus(window, cx)
                            } else {
                                self.root.focus(window, cx)
                            }
                        }
                    }
                }
            }
            Control::Back => {
                let choice = self.contexts.choice.take();
                let key = self.selected.as_ref().map(|(id, _)| id.clone());
                let text = self.prompt.read(cx).text(cx);
                let options = self.values(cx);
                let base = key
                    .as_ref()
                    .and_then(|id| self.known.get(id))
                    .map(|(_, fields)| fields);
                let dirty = key.is_none()
                    || (self.action != Action::Start && !text.is_empty())
                    || base.is_some_and(|base| {
                        (self.action == Action::Start
                            && base.prompt.as_ref().is_some_and(|prompt| prompt != &text))
                            || base
                                .options
                                .as_ref()
                                .is_some_and(|original| original != &options)
                    });
                if let Some(choice) = choice.filter(|_| key.is_none()) {
                    let title = self.title.read(cx).text(cx);
                    let suggested = choice
                        .intent
                        .instruction()
                        .map(|instruction| UiLanguage::label(cx, instruction).to_string());
                    let edited = !title.is_empty() || suggested.as_ref() != Some(&text);
                    self.contexts.save_target(
                        choice,
                        edited.then(|| {
                            Arc::new(Draft {
                                title,
                                text,
                                action: self.action,
                                revision: None,
                                options,
                            })
                        }),
                    );
                } else if dirty {
                    self.save_form(text, options, cx);
                } else {
                    self.drafts.remove(&key);
                }
                self.confirmation = None;
                self.editing = false;
                self.root.focus(window, cx);
            }
            Control::Retry(_) | Control::Resume => {
                self.action = match control {
                    Control::Retry(run) => Action::Retry(run),
                    _ => Action::Resume,
                };
                self.confirmation = None;
                let hint = if self.action == Action::Resume {
                    "Continuation instructions"
                } else {
                    "Retry instructions (optional)"
                };
                self.prompt.update(cx, |editor, cx| {
                    editor.set_placeholder_text(UiLanguage::label(cx, hint), window, cx)
                });
                self.prompt.focus_handle(cx).focus(window, cx)
            }
            Control::Prompt if self.contexts.choice.is_some() => self.root.focus(window, cx),
            Control::Title => self.prompt.focus_handle(cx).focus(window, cx),
            _ if self.recovery.is_some()
                && !matches!(control, Control::Check | Control::Copies) =>
            {
                self.message = Some("Review the task in Hub before retrying")
            }
            _ => {
                let command = if control == Control::Prompt {
                    if self.selected.is_none() {
                        Control::Create
                    } else if self.action == Action::Start {
                        Control::Save
                    } else {
                        Control::Preview
                    }
                } else {
                    control
                };
                self.root.focus(window, cx);
                if let Err(message) = self.submit(command, snapshot, cx) {
                    self.message = Some(message)
                }
            }
        }
        cx.notify();
    }
}

impl Render for Board {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut route = std::mem::take(&mut self.route);
        route.previous = std::mem::take(&mut route.stops);
        let mut body = v_flex()
            .id("live-tasks")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&route.scroll)
            .px_3()
            .pb_3()
            .gap_2();
        let Some(snapshot) = self.snapshot(cx) else {
            return body;
        };
        if self.editing
            && self.git.is_none()
            && self.collaboration.is_none()
            && !self.busy
            && self.comparison.is_none()
            && self.confirmation.is_none()
            && let Some((id, old)) = &self.selected
            && self.chats.contains_key(id)
            && self.card(&snapshot).is_none()
            && let Some(card) = snapshot.view.tasks.iter().find(|card| card.task_id == *id)
            && self.clean_chat_form(card, *old, cx)
        {
            self.open(Some(card), &snapshot, window, cx);
        }
        if self.collaboration.is_some() {
            body = body.child(self.render_collaboration(&mut route, window, cx));
            route.previous.clear();
            self.route = route;
            return body;
        }
        if !self.busy {
            self.recover_creation(&snapshot, cx);
            if !self.busy {
                self.recover_start(&snapshot, cx);
            }
        }
        let completed_sources = self.completed_sources(&snapshot, cx);
        let label = |text| UiLanguage::label(cx, text);
        let view = &snapshot.view;
        body = body.child(
            Label::new(snapshot.project.actual_root.clone())
                .color(Color::Muted)
                .size(LabelSize::Small)
                .truncate(),
        );
        if let Some(message) = self.message
            && self
                .recovery
                .as_ref()
                .is_none_or(|pending| reason(pending.error) != message)
        {
            body = body.child(Label::new(label(message)))
        }
        if self.busy {
            return body.child(Label::new(label("Awaiting Hub response")));
        }
        if !self.editing && self.git.is_none() {
            for entry in &self.saved_operations {
                let id = entry.id;
                body = body
                    .child(
                        Label::new(label(
                            if self
                                .journal_result
                                .is_some_and(|(selected, verified, _)| selected == id && verified)
                            {
                                "Receipt checked. Finish this record after manual review."
                            } else {
                                "Unfinished operation. It may not have been sent."
                            },
                        ))
                        .color(Color::Warning),
                    )
                    .child(Label::new(entry.action.method()))
                    .child(Label::new(id.to_string()).size(LabelSize::Small))
                    .child(route.button(
                        Control::CheckSaved(id),
                        Button::new(
                            format!("receipt-{id}"),
                            label("Grant access and check receipt"),
                        ),
                        window,
                        cx,
                    ));
                if let Some((selected, _, message)) = self.journal_result
                    && selected == id
                {
                    body = body.child(Label::new(label(message))).child(route.button(
                        Control::FinishSaved(id),
                        Button::new(format!("finish-{id}"), label("Finish manual review")),
                        window,
                        cx,
                    ));
                }
            }
        }
        if self.pending_remote_start(&snapshot, cx).is_some() {
            body = body
                .child(
                    Label::new(prepared::reconnect_message(
                        true,
                        matches!(UiLanguage::current(cx), UiLanguage::Russian),
                    ))
                    .color(Color::Warning),
                )
                .child(route.button(
                    Control::Git(prepared::Action::Reauthorize),
                    Button::new("remote-check", Self::remote_check_label(cx)),
                    window,
                    cx,
                ));
        }
        for (index, scope) in self
            .contexts
            .followup
            .iter()
            .enumerate()
            .filter(|(_, scope)| scope.retry)
        {
            let reason = label("Attempt not verified");
            let action = if scope.origin.is_some() {
                label("Check receipt")
            } else {
                label("Request Git access and verify")
            };
            body = body
                .child(Label::new(format!("#{} · {reason}", scope.task)))
                .child(route.button(
                    Control::Git(prepared::Action::VerifyOrigin(index)),
                    Button::new(("verify-origin", index), action),
                    window,
                    cx,
                ))
                .child(route.button(
                    Control::Git(prepared::Action::ForgetOrigin(index)),
                    Button::new(("forget-origin", index), label("Finish manual review")),
                    window,
                    cx,
                ));
        }
        for (position, (operation, index, tests)) in completed_sources.into_iter().enumerate() {
            body = body.child(Label::new(tests)).child(route.button(
                Control::Context(context_preview::ButtonAction::RepeatTests(operation, index)),
                Button::new(("hub-repeat", position), label("Run failed tests")),
                window,
                cx,
            ));
        }
        #[cfg(all(unix, feature = "context-queue-test"))]
        if let Some(receipt) = &self.queued_selection
            && snapshot.enqueue_context
            && snapshot.writable
            && !self.editing
            && receipt.project_id == view.project_id
        {
            use agent_hub::client::selection_queue::{Observation, current};
            let state = match current(view, receipt) {
                Observation::Queued(row) => queued_label(&row, view, cx),
                Observation::Started => label("Run accepted").to_string(),
                Observation::Removed => label("Removed from queue").to_string(),
                Observation::Refresh => label("Refresh queue status").to_string(),
            };
            body = body.child(Label::new(format!(
                "#{} · {} · {}",
                receipt.task.task_id,
                label("Queue request accepted"),
                state
            )));
        }
        if let Some((_, operation)) = &self.manual_start {
            body = body
                .child(Label::new(label(reason(Kind::OutcomeUnknown))).color(Color::Warning))
                .child(Label::new(operation.0.to_string()).size(LabelSize::Small))
                .child(route.button(
                    Control::CheckStart,
                    Button::new("check-start", label("Check receipt")),
                    window,
                    cx,
                ))
                .child(route.button(
                    Control::FinishStart,
                    Button::new("finish-start", label("Finish manual review")),
                    window,
                    cx,
                ));
        }
        if let Some(pending) = &self.recovery
            && let Some(id) = pending.command.operation()
        {
            body = body
                .child(Label::new(label(reason(pending.error))).color(Color::Warning))
                .child(Label::new(id.0.to_string()).size(LabelSize::Small))
                .child(Label::new(pending.text.clone()))
                .child(route.button(
                    Control::Check,
                    Button::new("check", label("Check receipt")),
                    window,
                    cx,
                ))
                .child(route.button(
                    Control::Finish,
                    Button::new("finish", label("Finish manual review")),
                    window,
                    cx,
                ));
        }
        let local_hint = self.git.is_none();

        if local_hint && let Some(choice) = &self.contexts.choice {
            body = body
                .child(Label::new(label(if self.editing {
                    "The selection stays local until you request a preview."
                } else {
                    "Choose a planned task or create a new task"
                })))
                .child(Label::new(choice.fragment.location()).truncate());
            if !self.editing {
                body = body.child(route.button(
                    Control::CancelTarget,
                    Button::new("cancel-target", label("Cancel")),
                    window,
                    cx,
                ));
            }
        }
        if self.git.is_some() {
            body = body.child(self.git_form(&mut route, window, cx));
            route.previous.clear();
            self.route = route;
            return body;
        }
        if self.queues.stopping.is_some() {
            body = body.child(Label::new(label("Waiting for task to stop")).color(Color::Warning));
        }
        if self.contexts.open {
            body = body.child(self.render_context(&snapshot, &mut route, window, cx));
        } else if self.inbox.is_some() {
            body = body.child(self.render_inbox(&snapshot, &mut route, window, cx));
        } else if self.queues.open {
            body = body.child(self.render_queues(&snapshot, &mut route, window, cx));
        } else if !self.editing {
            body = body
                .child(
                    h_flex()
                        .gap_1()
                        .child(route.editor(Control::Search, &self.search, window, cx))
                        .child(route.button(
                            Control::Archive,
                            Button::new("archive", label("Archive")).toggle_state(self.archive),
                            window,
                            cx,
                        )),
                )
                .child(route.button(
                    Control::New,
                    Button::new("create", label("New task")).style(ButtonStyle::Filled),
                    window,
                    cx,
                ));
            body = body.child(
                h_flex()
                    .flex_wrap()
                    .child(route.button(
                        Control::Filter,
                        Button::new(
                            "filter",
                            label(FILTERS.get(self.filter).copied().unwrap_or("All tasks")),
                        ),
                        window,
                        cx,
                    ))
                    .when(
                        snapshot.creation.is_none() && !snapshot.restricted_execution,
                        |row| {
                            row.child(route.button(
                                Control::Copies,
                                Button::new("copies", label("Working copies")),
                                window,
                                cx,
                            ))
                        },
                    ),
            );
            body = body.child(
                route.button(
                    Control::ProjectFilter,
                    Button::new("project-filter", label("Project filter"))
                        .toggle_state(self.project_filter.is_some()),
                    window,
                    cx,
                ),
            );
            if let Some(filter) = &self.project_filter {
                body = body.child(h_flex().flex_none().child(route.editor(
                    Control::ProjectQuery,
                    filter,
                    window,
                    cx,
                )));
            }
            for (path, _) in &self.copies {
                body = body.child(route.button(
                    Control::Visit(path.clone()),
                    Button::new(SharedString::from(path.clone()), path.clone()),
                    window,
                    cx,
                ));
            }
            if snapshot.messages
                || self.queues.has_drafts(cx)
                || view.tasks.iter().any(|card| {
                    card.allowed_actions.iter().any(|action| {
                        action.starts_with("queue.")
                            || matches!(action.as_str(), "tasks.stop" | "tasks.archive")
                    })
                })
            {
                body = body.child(route.button(
                    Control::Queue(queues::ButtonAction::Show),
                    Button::new("open-queues", label("Open queue")),
                    window,
                    cx,
                ));
            }
            let cards = self.visible(&snapshot, cx);
            if cards.is_empty() {
                body = body.child(Label::new(label("No matching tasks")))
            }
            for card in cards {
                let id = &card.task_id;
                let mut row = v_flex()
                    .gap_1()
                    .flex_none()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().colors().element_background)
                    .child(Label::new(format!("#{id}  {}", card.title)).truncate());
                if !card.archived
                    && let Some((state, color)) = super::alerts::outcome(view, id)
                {
                    row = row.child(Label::new(label(state)).color(color));
                }
                if let Some(item) = view.queue.iter().find(|entry| entry.task_id == *id) {
                    let color = if item.state == QueueState::Waiting && item.reason == "preparing" {
                        Color::Accent
                    } else {
                        Color::Warning
                    };
                    row = row.child(Label::new(queued_label(item, view, cx)).color(color));
                } else if let Some(active) = view.active.iter().find(|entry| entry.task_id == *id) {
                    let status = if active.run.is_none() {
                        "Preparing run"
                    } else {
                        "Running"
                    };
                    row = row.child(Label::new(label(status)).color(Color::Accent))
                }
                let mut seen = std::collections::HashSet::new();
                for item in view
                    .pending
                    .iter()
                    .filter(|entry| entry.task_id == *id && seen.insert(&entry.request_id))
                {
                    row = row.child(Label::new(item.text.clone()).color(Color::Warning));
                    if snapshot.interactions
                        && matches!(item.kind, Decision::Approval | Decision::Question)
                        && let Some(key) = inbox::Key::from_pending(item)
                    {
                        row = row.child(route.button(
                            Control::Decision(inbox::Action::Open(key)),
                            Button::new(
                                SharedString::from(format!("hub-pending-{}", item.request_id)),
                                label("Review request"),
                            ),
                            window,
                            cx,
                        ));
                    } else {
                        row = row.child(
                            Label::new(label(
                                if self.source.read(cx).project.read(cx).is_remote() {
                                    "This request cannot be answered through this SSH connection."
                                } else if item.details_error.is_some() {
                                    "Request too large. Open in Agent Hub Desktop"
                                } else {
                                    "Confirm in Agent Hub Desktop"
                                },
                            ))
                            .color(Color::Warning),
                        );
                        if self.source.read(cx).project.read(cx).is_local()
                            && item.details_error.is_some()
                        {
                            row = row.child(route.button(
                                Control::DesktopSettings(item.request_id.clone()),
                                Button::new(
                                    SharedString::from(format!("hub-desktop-{}", item.request_id)),
                                    label("Desktop connection settings"),
                                ),
                                window,
                                cx,
                            ));
                        }
                    }
                }
                let mut attempts = view
                    .results
                    .iter()
                    .filter(|entry| entry.task_id == *id)
                    .collect::<Vec<_>>();
                attempts.sort_by_key(|attempt| (attempt.step, attempt.run));
                let mut step = None;
                for attempt in attempts {
                    if step != Some(attempt.step) {
                        step = Some(attempt.step);
                        let title = format!("{} {}", label("Saved step"), attempt.step);
                        if Action::Retry(attempt.run).can_preview(&snapshot, card)
                            && attempt_count(&snapshot, card) < 32
                        {
                            row = row.child(route.button(
                                Control::Step(id.clone(), attempt.run),
                                Button::new(
                                    SharedString::from(format!("step-{id}-{}", attempt.step)),
                                    title,
                                ),
                                window,
                                cx,
                            ));
                        } else {
                            row = row.child(
                                Label::new(title)
                                    .color(Color::Accent)
                                    .size(LabelSize::Small),
                            );
                        }
                    }
                    let state = match attempt.state {
                        RunState::Completed => "Completed",
                        RunState::Failed => "Failed",
                        RunState::Running => "Running",
                        RunState::Interrupted => "Interrupted",
                        RunState::Unknown => "Unknown",
                    };
                    let source = attempt
                        .retry_of
                        .map_or_else(String::new, |run| format!(" · {} {run}", label("Retry of")));
                    row = row.child(
                        Label::new(format!(
                            "{} {} · {}{source}",
                            label("Attempt"),
                            attempt.run,
                            label(state)
                        ))
                        .size(LabelSize::Small),
                    );
                }
                if can_open_card(
                    card,
                    snapshot.configured_context || snapshot.native_execution.second_opinion,
                ) || can_request_git(&snapshot, card)
                {
                    row = row.child(route.button(
                        Control::Open(id.clone()),
                        Button::new(
                            SharedString::from(format!("task-{id}")),
                            label("Draft and preview"),
                        ),
                        window,
                        cx,
                    ));
                }
                body = body.child(row)
            }
        } else {
            body = body.child(route.button(
                Control::Back,
                Button::new("back", label("Back to tasks")),
                window,
                cx,
            ));
            if self.selected.is_none() {
                body = body
                    .child(h_flex().flex_none().child(route.editor(
                        Control::Title,
                        &self.title,
                        window,
                        cx,
                    )))
                    .child(h_flex().flex_none().child(route.editor(
                        Control::Prompt,
                        &self.prompt,
                        window,
                        cx,
                    )));
                let preparation = (self.contexts.choice.is_some() || snapshot.configured_context)
                    && self.git_home(cx).is_some()
                    && (snapshot.configured_context || cfg!(feature = "git-context-test"));
                let git = preparation && (!snapshot.configured_context || snapshot.configured_git);
                let workspace = preparation
                    && snapshot.configured_context
                    && (!snapshot.restricted_execution || snapshot.native_execution.workspace);
                let mut can_create = snapshot.creation.is_none() && !snapshot.restricted_execution;
                if let Some(choice) = &snapshot.creation {
                    if choice.rules.git.is_none()
                        && !choice.rules.isolate_new_tasks
                        && !choice.agents.is_empty()
                    {
                        let revision = choice.rules.rules_revision.0;
                        body = body
                            .child(Label::new(label("Choose an agent")))
                            .child(Label::new(creation_rules_label(
                                revision,
                                &choice.rules.text,
                                matches!(UiLanguage::current(cx), UiLanguage::Russian),
                            )));
                        for (index, agent) in choice.agents.iter().enumerate() {
                            let selected =
                                self.chosen_agent
                                    .as_ref()
                                    .is_some_and(|(id, name, number)| {
                                        *id == snapshot.session_id
                                            && name == &agent.backend
                                            && *number == revision
                                    });
                            can_create |= selected;
                            body = body.child(
                                route.button(
                                    Control::ChooseAgent(agent.backend.clone(), revision),
                                    Button::new(("native-agent", index), agent.backend.clone())
                                        .toggle_state(selected),
                                    window,
                                    cx,
                                ),
                            );
                        }
                    } else if let Some(hint) = creation_hint(
                        git,
                        workspace,
                        matches!(UiLanguage::current(cx), UiLanguage::Russian),
                    ) {
                        body = body.child(div().text_sm().child(hint));
                    } else {
                        body = body.child(Label::new(label("Creation requires an available agent and project rules without Git or isolation.")));
                    }
                }
                body = body.when(
                    (!snapshot.configured_context || snapshot.creation.is_some()) && can_create,
                    |body| {
                        body.child(route.button(
                            Control::Create,
                            Button::new("create", label("Create task")).style(ButtonStyle::Filled),
                            window,
                            cx,
                        ))
                    },
                );
                if preparation {
                    if git {
                        body = body.child(route.button(
                            Control::Git(prepared::Action::Access),
                            Button::new(
                                "access-git",
                                "Git · tasks.read + tasks.write + git.prepare",
                            ),
                            window,
                            cx,
                        ));
                    }
                    if workspace {
                        body = body.child(route.button(
                            Control::Git(prepared::Action::WorkspaceAccess),
                            Button::new(
                                "workspace-access",
                                label("Workspace · tasks.read + tasks.write"),
                            ),
                            window,
                            cx,
                        ));
                    }
                }
            } else if let Some(card) = self.card(&snapshot) {
                body = body.child(Label::new(format!(
                    "#{}  {} · {} {}",
                    card.task_id,
                    card.title,
                    label("Revision"),
                    card.revision.0
                )));
                let attempts = view
                    .results
                    .iter()
                    .filter(|attempt| attempt.task_id == card.task_id)
                    .collect::<Vec<_>>();
                if snapshot.creation.is_none()
                    && allowed(card, "tasks.edit")
                    && let Some((revision, base)) = self.known.get(&card.task_id)
                    && revision.0 == card.revision.0
                    && let Some(options) = &base.options
                {
                    body = body.child(
                        route.button(
                            Control::Options,
                            Button::new("options", label("Task options"))
                                .toggle_state(self.options_open),
                            window,
                            cx,
                        ),
                    );
                    if self.options_open {
                        if snapshot.configured_context {
                            body = body.child(Label::new(label("Leave mode and effort empty to inherit them. Use the available model or leave it empty.")));
                        }
                        for (index, (name, editor)) in
                            FIELDS.into_iter().zip(&self.fields).enumerate()
                        {
                            body = body.child(
                                h_flex()
                                    .flex_none()
                                    .gap_1()
                                    .child(Label::new(label(name)))
                                    .child(route.editor(
                                        Control::OptionField(index),
                                        editor,
                                        window,
                                        cx,
                                    )),
                            );
                        }
                        if *options != self.values(cx) {
                            body = body.child(route.button(
                                Control::SaveOptions,
                                Button::new("save-options", label("Save task options")),
                                window,
                                cx,
                            ));
                        }
                    }
                }
                if attempts.len() >= 32 {
                    body = body.child(Label::new(label("Attempt limit reached (32)")));
                    let local = self.prompt.read(cx).text(cx);
                    if !local.is_empty() {
                        body = body
                            .child(Label::new(label("Local draft")).color(Color::Accent))
                            .child(Label::new(local))
                            .child(route.button(
                                Control::CopyDraft,
                                Button::new("copy-limit", label("Copy draft")),
                                window,
                                cx,
                            ))
                            .child(route.button(
                                Control::DiscardDraft,
                                Button::new("discard-limit", label("Discard local draft")),
                                window,
                                cx,
                            ));
                    }
                } else {
                    if !attempts.is_empty() && Action::Resume.can_preview(&snapshot, card) {
                        body = body
                            .child(
                                route.button(
                                    Control::Resume,
                                    Button::new("resume", label("Continue task"))
                                        .toggle_state(self.action == Action::Resume),
                                    window,
                                    cx,
                                ),
                            )
                            .child(Label::new(label("Retry attempt")).size(LabelSize::Small))
                            .child(
                                h_flex().gap_1().flex_wrap().children(
                                    attempts
                                        .iter()
                                        .filter(|attempt| {
                                            Action::Retry(attempt.run).can_preview(&snapshot, card)
                                        })
                                        .map(|attempt| {
                                            route.button(
                                                Control::Retry(attempt.run),
                                                Button::new(
                                                    ("retry", attempt.run.get() as usize),
                                                    format!("#{}", attempt.run),
                                                )
                                                .toggle_state(
                                                    self.action == Action::Retry(attempt.run),
                                                ),
                                                window,
                                                cx,
                                            )
                                        }),
                                ),
                            );
                    }
                    if self.show_prompt(&snapshot) {
                        body = body.child(h_flex().flex_none().child(route.editor(
                            Control::Prompt,
                            &self.prompt,
                            window,
                            cx,
                        )))
                    }
                    if self.action == Action::Start
                        && self.show_prompt(&snapshot)
                        && self.known.get(&card.task_id).is_some_and(|(_, base)| {
                            base.prompt.as_ref() != Some(&self.prompt.read(cx).text(cx))
                        })
                    {
                        body = body.child(
                            route.button(
                                Control::Save,
                                Button::new("save", label("Save instructions"))
                                    .style(ButtonStyle::Filled),
                                window,
                                cx,
                            ),
                        );
                    } else if snapshot.missing_policy {
                        body = body.child(
                            div()
                                .text_sm()
                                .child(label(agent_hub::client::git_preview::MISSING_POLICY)),
                        );
                    } else if snapshot.configured_context && self.action == Action::Start {
                        if self.git_home(cx).is_some() {
                            if card.opinion_of.is_none()
                                && can_request_git(&snapshot, card)
                                && (allowed(card, "git.preview") || allowed(card, "tasks.preview"))
                            {
                                body = body.child(route.button(
                                    Control::Git(prepared::Action::Access),
                                    Button::new(
                                        "access-git",
                                        "Git · tasks.read + tasks.write + git.prepare",
                                    ),
                                    window,
                                    cx,
                                ));
                            }
                            if card.opinion_of.is_none()
                                && (!snapshot.restricted_execution
                                    || snapshot.native_execution.workspace)
                                && self.show_prompt(&snapshot)
                                && allowed(card, "tasks.preview")
                            {
                                body = body.child(route.button(
                                    Control::Git(prepared::Action::WorkspaceAccess),
                                    Button::new(
                                        "workspace-access",
                                        label("Workspace · tasks.read + tasks.write"),
                                    ),
                                    window,
                                    cx,
                                ));
                            }
                        }
                    } else if self.action.can_preview(&snapshot, card) {
                        if self.context_available(&snapshot, card, cx)
                            || self.has_context(&snapshot, &card.task_id, cx)
                        {
                            body = body.child(route.button(
                                Control::Context(context_preview::ButtonAction::Open),
                                Button::new("context-open", label("Review local context")),
                                window,
                                cx,
                            ));
                        }
                        body = body.child(
                            route.button(
                                Control::Preview,
                                Button::new("preview", label("Preview plan"))
                                    .style(ButtonStyle::Filled),
                                window,
                                cx,
                            ),
                        );
                    }
                }
            } else {
                body = body.child(
                    Label::new(label("Task changed. Compare revisions")).color(Color::Warning),
                );
                if let Some((id, old)) = &self.selected {
                    let original = self.known.get(id).map(|(_, base)| base);
                    body = body.child(
                        Label::new(format!("{} · {}", label("Original version"), old.0))
                            .color(Color::Accent),
                    );
                    if let Some(base) = original {
                        body = body.child(Label::new(base.describe(cx)));
                    }
                    let local = Fields {
                        prompt: Some(self.prompt.read(cx).text(cx)),
                        options: original
                            .and_then(|base| base.options.as_ref())
                            .map(|_| self.values(cx)),
                    };
                    body = body
                        .child(Label::new(label("Local draft")).color(Color::Accent))
                        .child(Label::new(local.describe(cx)));
                    if let Some(latest) = view
                        .tasks
                        .iter()
                        .find(|card| card.task_id == *id && allowed(card, "tasks.edit"))
                    {
                        if let Some((revision, base)) = self
                            .comparison
                            .as_ref()
                            .filter(|(revision, _)| revision.0 == latest.revision.0)
                        {
                            body = body
                                .child(
                                    Label::new(format!(
                                        "{} · {}",
                                        label("Current version"),
                                        revision.0
                                    ))
                                    .color(Color::Accent),
                                )
                                .child(Label::new(base.describe(cx)));
                            body = body.child(route.button(
                                Control::CopyDraft,
                                Button::new("copy-draft", label("Copy draft")),
                                window,
                                cx,
                            ));
                            let count = attempt_count(&snapshot, latest);
                            if base.prompt.is_none() || base.options.is_none() {
                                body=body.child(Label::new(label("Hub did not provide all editable fields. Copy your draft before reloading.")).color(Color::Warning));
                            } else if count > 0 && self.action == Action::Start {
                                body=body.child(Label::new(label("The task has already run. The original instructions are read-only.")));
                                if count < 32 && allowed(latest, "tasks.preview") {
                                    body = body.child(route.button(
                                        Control::Transfer,
                                        Button::new(
                                            "transfer",
                                            label("Use draft for continuation"),
                                        ),
                                        window,
                                        cx,
                                    ));
                                }
                            } else {
                                body = body.child(route.button(
                                    Control::Keep,
                                    Button::new("keep", label("Keep my changes")),
                                    window,
                                    cx,
                                ));
                            }
                            body = body.child(route.button(
                                Control::Reload,
                                Button::new("reload", label("Use current version")),
                                window,
                                cx,
                            ));
                        } else {
                            body = body.child(route.button(
                                Control::Compare,
                                Button::new("compare", label("Compare revisions")),
                                window,
                                cx,
                            ));
                        }
                    }
                }
            }
            if let Some(confirmation) = &self.confirmation
                && Arc::ptr_eq(&confirmation.snapshot, &snapshot)
            {
                let plan = &confirmation.plan;
                if !confirmation.permitted() {
                    let reason = match plan.wait_reason.as_deref() {
                        Some(reason) => waiting_label(
                            QueueState::Waiting,
                            reason,
                            plan.occupied_by.as_deref(),
                            view,
                            cx,
                        ),
                        None => label("Launch not permitted by plan").to_owned(),
                    };
                    body = body.child(Label::new(reason).color(Color::Warning));
                }
                body = body.child(
                    v_flex()
                        .flex_none()
                        .gap_1()
                        .rounded_md()
                        .p_2()
                        .bg(cx.theme().colors().element_background)
                        .child(Label::new(label("Plan preview")).color(Color::Accent))
                        .child(div().w_full().text_sm().child(plan_details(
                            plan,
                            confirmation.execution.as_deref(),
                            matches!(UiLanguage::current(cx), UiLanguage::Russian),
                        )))
                        .child(
                            Label::new(format!(
                                "{} · {} {}",
                                plan.base,
                                label("Rules revision"),
                                plan.rules_revision.0
                            ))
                            .size(LabelSize::Small),
                        )
                        .child(Label::new(label(EXACT_PROMPT)).color(Color::Accent))
                        .child(div().w_full().text_sm().child(plan.prompt.clone())),
                );
                if confirmation.permitted() {
                    body = body.child(route.button(
                        Control::Launch,
                        Button::new("launch", label("Run this plan")).style(ButtonStyle::Filled),
                        window,
                        cx,
                    ))
                }
            }
        }
        if (snapshot.configured_context
            || (snapshot.writable && snapshot.native_execution.second_opinion))
            && !self.contexts.open
            && self.inbox.is_none()
            && !self.queues.open
            && self.source.read(cx).working_selection(cx).is_some()
        {
            body = body.child(self.extension_buttons(&snapshot, &mut route, window, cx));
        }
        if !self.editing
            && self.receipt_store.is_some()
            && self
                .journal_valid
                .load(std::sync::atomic::Ordering::Acquire)
        {
            body = body.child(route.button(
                Control::ListSaved,
                Button::new("list-saved", label("Show unfinished operations")),
                window,
                cx,
            ));
        }
        if snapshot.restricted_execution
            && snapshot.native_execution.workspace
            && self
                .source
                .read(cx)
                .session
                .as_ref()
                .and_then(|session| session.state().welcome)
                .is_some_and(|welcome| !agent_hub::client::connection::summary_review(&welcome))
        {
            body = body.child(div().text_sm().child(label(WORKSPACE_RESULTS_UNAVAILABLE)));
        }
        route.previous.clear();
        self.route = route;
        body
    }
}

const EXACT_PROMPT: &str =
    "Exact prompt. Project rules do not change the Hub actions listed above.";

#[test]
fn exact_prompt_heading_follows_the_interface_language() {
    assert_eq!(UiLanguage::English.translate(EXACT_PROMPT), EXACT_PROMPT);
    assert_eq!(
        UiLanguage::Russian.translate(EXACT_PROMPT),
        "Точный текст запроса. Правила проекта не меняют указанные выше действия Hub."
    );
}

const WORKSPACE_RESULTS_UNAVAILABLE: &str = "Hub cannot show Workspace results in the IDE. Check review support and the availability of Git and Python on the Hub host.";

fn board_language(russian: bool) -> UiLanguage {
    if russian {
        UiLanguage::Russian
    } else {
        UiLanguage::English
    }
}

fn creation_hint(git: bool, workspace: bool, russian: bool) -> Option<&'static str> {
    Some(board_language(russian).translate(match (git, workspace) {
        (true, true) => {
            "Choose Git preparation or Workspace, then grant access and select an agent."
        }
        (true, false) => "Grant access to prepare a Git checkout and select an agent.",
        (false, true) => "Grant Workspace access and select an agent.",
        (false, false) => return None,
    }))
}

fn creation_rules_label(revision: u64, text: &str, russian: bool) -> String {
    let title = format!(
        "{} #{revision}",
        board_language(russian).translate("Project rules · revision")
    );
    if text.trim().is_empty() {
        title
    } else {
        format!("{title} · {text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workspace_results_explanation_uses_both_catalogs() {
        assert_eq!(
            UiLanguage::English.translate(WORKSPACE_RESULTS_UNAVAILABLE),
            WORKSPACE_RESULTS_UNAVAILABLE
        );
        assert_eq!(
            UiLanguage::Russian.translate(WORKSPACE_RESULTS_UNAVAILABLE),
            "Hub не поддерживает чтение результата Workspace в IDE. Проверьте возможности просмотра и наличие Git и Python на стороне Hub."
        );
    }

    #[test]
    fn creation_hint_tracks_visible_routes() {
        for russian in [true, false] {
            assert!(creation_hint(false, false, russian).is_none());
            for git in [true, false] {
                let hint = creation_hint(git, true, russian).expect("workspace");
                assert!(hint.contains(if russian { "без Git" } else { "Workspace" }));
                assert_eq!(
                    hint.contains(if russian {
                        "подготовку Git"
                    } else {
                        "Git preparation"
                    }),
                    git
                );
            }
            assert!(
                creation_hint(true, false, russian).is_some_and(|text| text.contains("Git")
                    && !text.contains("Workspace")
                    && !text.contains("без Git"))
            );
        }
    }

    #[test]
    fn creation_rules_show_the_revision_even_without_text() {
        for (russian, title) in [
            (true, "Правила проекта · редакция"),
            (false, "Project rules · revision"),
        ] {
            for empty in ["", "  "] {
                assert_eq!(
                    creation_rules_label(0, empty, russian),
                    format!("{title} #0")
                );
            }
            assert_eq!(
                creation_rules_label(17, "First\nВторое", russian),
                format!("{title} #17 · First\nВторое")
            );
        }
    }

    #[test]
    fn wait_reason_never_discloses_hidden_or_unrelated_tasks() -> anyhow::Result<()> {
        let cards: Vec<Card> = serde_json::from_value(json!([
            {"task_id":"6","title":"Owner","revision":"1","status":"planned","archived":false,"allowed_actions":[]}
        ]))?;
        let text = |reason, owner| waiting_text(QueueState::Waiting, reason, owner, &cards);
        assert_eq!(
            text("slots_full", Some("6")),
            ("All execution slots are busy", None)
        );
        assert_eq!(
            text("workspace_busy", Some("6")),
            ("Working copy busy", Some("6"))
        );
        for owner in [None, Some("secret")] {
            assert_eq!(text("workspace_busy", owner), ("Working copy busy", None));
        }
        assert_eq!(text("preparing", Some("6")), ("Preparing run", None));
        for reason in ["", "future"] {
            assert_eq!(text(reason, Some("6")), ("Waiting", None));
        }
        assert_eq!(
            waiting_text(QueueState::Paused, "workspace_busy", Some("6"), &cards),
            ("Paused", None)
        );
        Ok(())
    }

    #[test]
    fn search_uses_visible_order_and_skips_unavailable_cards() -> anyhow::Result<()> {
        for query in ["Same", "Задача"] {
            let cards: Vec<Card> = serde_json::from_value(json!([
                {"task_id":"4","title":format!("{query} older"),"revision":"1","status":"planned","archived":false,"allowed_actions":["tasks.edit"]},
                {"task_id":"5","title":format!("{query} newest"),"revision":"1","status":"planned","archived":false,"allowed_actions":["tasks.preview"]},
                {"task_id":"6","title":query,"revision":"1","status":"planned","archived":false,"allowed_actions":[]},
                {"task_id":"7","title":query,"revision":"1","status":"planned","archived":true,"allowed_actions":["tasks.edit"]}
            ]))?;
            let visible = ordered(&cards, false, query);
            assert_eq!(
                visible
                    .iter()
                    .map(|card| card.task_id.as_str())
                    .collect::<Vec<_>>(),
                ["6", "5", "4"]
            );
            assert_eq!(
                visible
                    .into_iter()
                    .find(|card| actionable(card))
                    .map(|card| card.task_id.as_str()),
                Some("5")
            );
            assert!(!ordered(&cards, true, query).into_iter().any(actionable));
            assert!(ordered(&cards, false, "missing").is_empty());
        }
        Ok(())
    }

    #[test]
    fn collaboration_card_opens_before_grant_without_editing_rights() -> anyhow::Result<()> {
        let mut card: Card = serde_json::from_value(
            json!({"task_id":"6","title":"Transferred","revision":"3","status":"planned","archived":false,"allowed_actions":["tasks.archive"]}),
        )?;
        assert!(can_open_card(&card, true));
        assert!(!can_open_card(&card, false));
        assert!(!actionable(&card));
        card.archived = true;
        assert!(!can_open_card(&card, true));
        Ok(())
    }

    #[test]
    fn chat_refresh_uses_only_the_opened_revision() {
        let known = (
            Counter(1),
            Fields {
                prompt: Some("initial".into()),
                options: None,
            },
        );
        assert_eq!(
            Fields::for_revision(Some(&known), Counter(1))
                .and_then(|fields| fields.prompt.as_deref()),
            Some("initial")
        );
        assert!(Fields::for_revision(Some(&known), Counter(2)).is_none());
    }

    #[test]
    fn rebase_only_overrides_changed_fields() {
        let old = ["old", "code", ""].map(String::from);
        let local = ["mine", "code", ""].map(String::from);
        let current = ["new", "plan", "high"].map(String::from);
        assert_eq!(
            merge_options(Some(&old), local.clone(), &current),
            ["mine", "plan", "high"]
        );
        assert_eq!(merge_options(None, local, &current), current);
    }

    #[test]
    fn both_step_actions_require_the_exact_server_permission() -> anyhow::Result<()> {
        for state in ["completed", "failed"] {
            let snapshot = Arc::new(Snapshot {
                restricted_execution: false,
                native_execution: Default::default(),
                configured_git: false,
                creation: None,
                configured_context: false,
                missing_policy: false,
                context: false,
                confirm_context: false,
                enqueue_context: false,
                session_id: Uuid::new_v4(),
                generation: 1,
                writable: true,
                messages: false,
                interactions: false,
                project: serde_json::from_value(
                    json!({"project_id":"p","actual_root":"/a","canonical_root":"/a","repository_id":"repo","confirmed":true}),
                )?,
                view: serde_json::from_value(
                    json!({"project_id":"p","cursor":{"epoch":"one","seq":"2"},"tasks":[{"task_id":"1","title":"Demo","revision":"4","archived":false,"status":"planned","allowed_actions":["tasks.edit","tasks.preview"]}],"active":[],"pending":[],"queue":[],"results":[{"task_id":"1","run":2,"step":1,"retry_of":1,"state":state}]}),
                )?,
            });
            let card = snapshot
                .view
                .tasks
                .first()
                .ok_or_else(|| anyhow::anyhow!("missing task"))?;
            let run = NonZeroU32::new(2).ok_or_else(|| anyhow::anyhow!("missing run"))?;
            for action in [Action::Retry(run), Action::Resume] {
                let text = if action == Action::Resume { "Next" } else { "" };
                let request = action
                    .preview(&snapshot, card, text.into())
                    .map_err(anyhow::Error::msg)?;
                let plan = serde_json::from_value(
                    json!({"project_id":"p","task_id":"1","revision":"4","rules_revision":"7","agent":"fixture","prompt":"Replacement","base":"workspace","policy":"offline","preview_id":"current","allowed_actions":["tasks.start"]}),
                )?;
                let mut confirmation = Confirmation {
                    execution: None,
                    snapshot: snapshot.clone(),
                    request,
                    plan,
                    action,
                };
                let operation = OperationId(Uuid::new_v4());
                assert!(confirmation.launch(operation.clone()).is_err());
                confirmation.plan.allowed_actions = Some(vec![action.method().into()]);
                confirmation.plan.wait_reason = Some("workspace_busy".into());
                assert!(confirmation.launch(operation.clone()).is_err());
                confirmation.plan.wait_reason = None;
                match confirmation
                    .launch(operation.clone())
                    .map_err(anyhow::Error::msg)?
                {
                    Command::Retry(retry) => {
                        assert_eq!(retry.run, run);
                        assert_eq!(retry.instructions, None);
                        assert_eq!(retry.preview_id, "current");
                        assert_eq!(retry.operation_id, operation)
                    }
                    Command::Resume(resume) => {
                        assert_eq!(resume.instructions, "Next");
                        assert_eq!(resume.rules_revision.0, 7);
                        assert_eq!(resume.expected_revision.0, 4);
                        assert_eq!(resume.operation_id, operation)
                    }
                    _ => anyhow::bail!("unexpected step"),
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
fn decision_snapshot() -> anyhow::Result<Snapshot> {
    use serde_json::json;
    Ok(Snapshot {
        restricted_execution: false,
        native_execution: Default::default(),
        configured_git: false,
        creation: None,
        configured_context: false,
        missing_policy: false,
        context: false,
        confirm_context: false,
        enqueue_context: false,
        session_id: Uuid::new_v4(),
        generation: 1,
        writable: true,
        messages: false,
        interactions: true,
        project: serde_json::from_value(
            json!({"project_id":"p","actual_root":"/a","canonical_root":"/a","repository_id":"repo","confirmed":true}),
        )?,
        view: serde_json::from_value(
            json!({"project_id":"p","cursor":{"epoch":"one","seq":"2"},"tasks":[{"task_id":"1","title":"Demo","revision":"4","archived":false,"status":"planned","allowed_actions":["tasks.edit","tasks.preview"]}],"active":[{"task_id":"1","run_token":"old","run":1,"role":"worker"}],"pending":[{"task_id":"1","run_token":"old","request_id":"r","kind":"question","revision":"4","text":"Proceed?","deadline":"2099-01-01T00:00:00Z"}],"queue":[],"results":[{"task_id":"1","run":2,"step":1,"retry_of":1,"state":"completed"}]}),
        )?,
    })
}
