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
use editor::{Editor, EditorEvent};
use gpui::{Entity, FocusHandle, Focusable};
use settings::UiLanguage;
use std::{collections::HashMap, num::NonZeroU32, sync::Arc};
use ui::prelude::*;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
enum Control {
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

    fn preview(
        self,
        snapshot: &Snapshot,
        card: &Card,
        text: String,
    ) -> Result<Preview, &'static str> {
        if !allowed(card, "tasks.preview") {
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
    snapshot: Arc<Snapshot>,
    request: Preview,
    plan: Plan,
    action: Action,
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

fn reason(kind: Kind) -> &'static str {
    match kind {
        Kind::AccessDenied | Kind::WrongProject | Kind::Expired => "No write access",
        Kind::OperationConflict => "Operation conflict. Verify manually",
        Kind::OutcomeUnknown => "Outcome unknown. Verify manually",
        Kind::StaleRevision | Kind::StaleRun | Kind::StaleResult => "Task changed. Reopen the task",
        Kind::StaleRules => "Rules changed. Preview again",
        Kind::Busy => "Working copy busy",
        Kind::Unsupported => "Task action unavailable",
        Kind::LimitExceeded => "Hub limit exceeded",
        _ => "Hub request failed",
    }
}

pub(super) struct Board {
    pub(super) overview: bool,
    source: Entity<Subscription>,
    session: Uuid,
    root: FocusHandle,
    route: Route<Control>,
    search: Entity<Editor>,
    title: Entity<Editor>,
    prompt: Entity<Editor>,
    archive: bool,
    editing: bool,
    selected: Option<(String, Counter)>,
    action: Action,
    known: HashMap<String, (Counter, String)>,
    drafts: HashMap<Option<String>, (String, String, Action, Option<Counter>)>,
    confirmation: Option<Confirmation>,
    message: Option<&'static str>,
    busy: bool,
    uncertain: bool,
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
                        current.map_or(0, |i| (i + 1) % stops.len())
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
        Self {
            overview: false,
            source,
            session,
            root,
            route: Route::default(),
            search,
            title: field("Task title", 1, window, cx),
            prompt: field("Task instructions", 3, window, cx),
            archive: false,
            editing: false,
            selected: None,
            action: Action::Start,
            known: HashMap::new(),
            drafts: HashMap::new(),
            confirmation: None,
            message: None,
            busy: false,
            uncertain: false,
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
    fn open(
        &mut self,
        card: Option<&Card>,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing = true;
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
            } else if let Some((revision, text)) = self.known.get(&card.task_id)
                && revision.0 == card.revision.0
            {
                prompt = text.clone();
            }
        }
        if let Some((saved_title, saved_text, action, revision)) = self.drafts.get(&id)
            && revision.map(|value| value.0) == card.map(|card| card.revision.0)
        {
            title = saved_title.clone();
            prompt = saved_text.clone();
            self.action = *action;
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
        for editor in [&self.title, &self.prompt] {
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
        self.selected.is_none()
            || self.action != Action::Start
            || self.card(snapshot).is_some_and(|card| {
                allowed(card, "tasks.edit")
                    && self
                        .known
                        .get(&card.task_id)
                        .is_some_and(|(revision, _)| revision.0 == card.revision.0)
            })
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
            Control::Create if self.selected.is_none() => {
                if title.trim().is_empty() || title.len() > 256 {
                    return Err("Enter a title (up to 256 bytes)");
                }
                if text.trim().is_empty() {
                    return Err("Enter task instructions");
                }
                if text.len() > 16384 {
                    return Err("Instructions exceed 16,384 UTF-8 bytes");
                }
                Command::Create(Create {
                    project_id,
                    operation_id,
                    title,
                    prompt: text.clone(),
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
                    prompt: Some(text.clone()),
                    options: None,
                })
            }
            Control::Preview => {
                let card = card.ok_or("Task changed. Reopen the task")?;
                if action == Action::Start
                    && self.show_prompt(&snapshot)
                    && self
                        .known
                        .get(&card.task_id)
                        .is_some_and(|(_, known)| *known != text)
                {
                    return Err("Save instructions first");
                }
                let request = action.preview(&snapshot, card, text.clone())?;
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
        let future = self
            .source
            .read(cx)
            .session
            .as_ref()
            .ok_or("No write access")?
            .submit(snapshot.clone(), command);
        self.confirmation = None;
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = future.await;
            if this
                .update(cx, |this, cx| {
                    this.busy = false;
                    this.message = match result {
                        Ok(Response::Plan(plan)) => {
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
                        Ok(Response::Receipt(receipt)) => {
                            let card = receipt.task;
                            this.drafts
                                .remove(&this.selected.as_ref().map(|(id, _)| id.clone()));
                            if control == Control::Launch {
                                this.editing = false;
                                this.selected = None;
                                this.known.remove(&card.task_id);
                                Some("Run accepted")
                            } else {
                                this.selected = Some((card.task_id.clone(), card.revision));
                                this.known.insert(card.task_id, (card.revision, text));
                                Some(if control == Control::Create {
                                    "Task created"
                                } else {
                                    "Task updated"
                                })
                            }
                        }
                        Err(kind) => {
                            this.uncertain =
                                matches!(kind, Kind::OutcomeUnknown | Kind::OperationConflict);
                            Some(reason(kind))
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

impl Form<Control> for Board {
    fn activate(&mut self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        if self.busy {
            return;
        }
        self.message = None;
        match control {
            Control::Archive => self.archive = !self.archive,
            Control::New => self.open(None, &snapshot, window, cx),
            Control::Search | Control::Open(_) => {
                let query = self.search.read(cx).text(cx).to_lowercase();
                if let Some(card) = snapshot.view.tasks.iter().find(|card| {
                    card.archived == self.archive
                        && match &control {
                            Control::Open(id) => card.task_id == *id,
                            _ => format!("#{} {}", card.task_id, card.title.to_lowercase())
                                .contains(&query),
                        }
                }) {
                    self.open(Some(card), &snapshot, window, cx)
                }
            }
            Control::Back => {
                self.drafts.insert(
                    self.selected.as_ref().map(|(id, _)| id.clone()),
                    (
                        self.title.read(cx).text(cx),
                        self.prompt.read(cx).text(cx),
                        self.action,
                        self.selected.as_ref().map(|(_, revision)| *revision),
                    ),
                );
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
            Control::Title => self.prompt.focus_handle(cx).focus(window, cx),
            _ if self.uncertain => self.message = Some("Review the task in Hub before retrying"),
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
        let label = |text| UiLanguage::label(cx, text);
        let view = &snapshot.view;
        body = body.child(
            Label::new(snapshot.project.actual_root.clone())
                .color(Color::Muted)
                .size(LabelSize::Small)
                .truncate(),
        );
        if let Some(message) = self.message {
            body = body.child(Label::new(label(message)))
        }
        if self.busy {
            return body.child(Label::new(label("Awaiting Hub response")));
        }
        if self.uncertain {
            return body.child(
                Label::new(label("Review the task in Hub before retrying")).color(Color::Warning),
            );
        }
        if !self.editing {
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
            let query = self.search.read(cx).text(cx).to_lowercase();
            let mut cards = view
                .tasks
                .iter()
                .filter(|card| {
                    card.archived == self.archive
                        && format!("#{} {}", card.task_id, card.title.to_lowercase())
                            .contains(&query)
                })
                .collect::<Vec<_>>();
            cards.sort_by_key(|card| {
                std::cmp::Reverse(card.task_id.parse::<u64>().unwrap_or_default())
            });
            for card in cards {
                let id = &card.task_id;
                let mut row = v_flex()
                    .gap_1()
                    .flex_none()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().colors().element_background)
                    .child(Label::new(format!("#{id}  {}", card.title)).truncate());
                if view.active.iter().any(|entry| entry.task_id == *id) {
                    row = row.child(Label::new(label("Running")).color(Color::Accent))
                }
                for item in view.pending.iter().filter(|entry| entry.task_id == *id) {
                    row = row
                        .child(
                            Label::new(label("Confirm in Agent Hub Desktop")).color(Color::Warning),
                        )
                        .child(Label::new(item.text.clone()));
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
                        row = row.child(
                            Label::new(format!("{} {}", label("Saved step"), attempt.step))
                                .color(Color::Accent)
                                .size(LabelSize::Small),
                        )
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
                if allowed(card, "tasks.preview") || allowed(card, "tasks.edit") {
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
                    )))
                    .child(route.button(
                        Control::Create,
                        Button::new("create", label("Create task")).style(ButtonStyle::Filled),
                        window,
                        cx,
                    ));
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
                if attempts.len() >= 32 {
                    body = body.child(Label::new(label("Attempt limit reached (32)")));
                } else {
                    if !attempts.is_empty() && allowed(card, "tasks.preview") {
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
                            .child(h_flex().gap_1().flex_wrap().children(attempts.iter().map(
                                |attempt| {
                                    route.button(
                                        Control::Retry(attempt.run),
                                        Button::new(
                                            ("retry", attempt.run.get() as usize),
                                            format!("#{}", attempt.run),
                                        )
                                        .toggle_state(self.action == Action::Retry(attempt.run)),
                                        window,
                                        cx,
                                    )
                                },
                            )));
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
                        && self
                            .known
                            .get(&card.task_id)
                            .is_some_and(|(_, text)| *text != self.prompt.read(cx).text(cx))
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
                    } else if allowed(card, "tasks.preview") {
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
                body = body
                    .child(Label::new(label("Task changed. Reopen the task")).color(Color::Warning))
            }
            if let Some(confirmation) = &self.confirmation
                && Arc::ptr_eq(&confirmation.snapshot, &snapshot)
            {
                let plan = &confirmation.plan;
                body = body.child(
                    v_flex()
                        .flex_none()
                        .gap_1()
                        .rounded_md()
                        .p_2()
                        .bg(cx.theme().colors().element_background)
                        .child(Label::new(label("Plan preview")).color(Color::Accent))
                        .child(Label::new(format!(
                            "{} · {} · {}",
                            plan.agent,
                            plan.model.as_deref().unwrap_or_default(),
                            plan.policy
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
                        .child(div().w_full().text_sm().child(plan.prompt.clone())),
                );
                if confirmation.permitted() {
                    body = body.child(route.button(
                        Control::Launch,
                        Button::new("launch", label("Run this plan")).style(ButtonStyle::Filled),
                        window,
                        cx,
                    ))
                } else {
                    let reason = match plan.wait_reason.as_deref() {
                        Some("workspace_busy") => "Working copy busy",
                        _ => "Launch not permitted by plan",
                    };
                    body = body.child(Label::new(label(reason)).color(Color::Warning));
                }
            }
        }
        route.previous.clear();
        self.route = route;
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn both_step_actions_require_the_exact_server_permission() -> anyhow::Result<()> {
        for state in ["completed", "failed"] {
            let snapshot = Arc::new(Snapshot {
                session_id: Uuid::new_v4(),
                generation: 1,
                writable: true,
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
