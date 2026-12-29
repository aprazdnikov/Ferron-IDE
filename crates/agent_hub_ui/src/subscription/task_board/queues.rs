use super::*;

const CHANGED: &str = "Queue changed. Review again";
const DENIED: &str = "Task action unavailable";
const HEAD_ONLY: &str = "Only the first message will run. The rest stay paused.";
const LIMIT: &str = "Attempt limit reached (32)";

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ButtonAction {
    Show,
    Back,
    Task(String),
    Stop(String, u64, String),
    Archive(String, u64, bool),
    Refresh,
    Edit(usize, u64),
    Move(usize, usize, u64),
    Remove(usize, u64),
    MessageInput,
    ContinuationInput,
    CopyContinuation,
    DiscardContinuation,
    Save,
    Recheck,
    AsNew,
    Discard,
    Copy,
    Enqueue,
    ResumeRun,
    Dequeue,
    ResumeMessages,
    Confirm,
    Cancel,
}

struct Origin {
    revision: u64,
    index: usize,
    original: String,
}

struct DraftEditor {
    editor: Entity<Editor>,
    origin: Option<Origin>,
}

struct Confirmation {
    execution: Option<Box<(g06::Execution, String)>>,
    snapshot: Arc<Snapshot>,
    command: Command,
    plan: Option<Plan>,
    text: String,
    all: Vec<String>,
}

#[derive(PartialEq, Eq)]
struct MessageAccess {
    task: String,
    revision: u64,
    actions: std::collections::BTreeSet<String>,
}

impl From<&Card> for MessageAccess {
    fn from(card: &Card) -> Self {
        Self {
            task: card.task_id.clone(),
            revision: card.revision.0,
            actions: card
                .allowed_actions
                .iter()
                .filter(|name| name.starts_with("messages."))
                .cloned()
                .collect(),
        }
    }
}

impl MessageAccess {
    fn matches_reply(&self, reply: &MessagesReply) -> bool {
        self.actions.iter().map(String::as_str).eq(reply
            .allowed_actions
            .iter()
            .map(String::as_str)
            .filter(|action| action.starts_with("messages."))
            .collect::<std::collections::BTreeSet<_>>())
    }
}

#[derive(Default)]
pub(super) struct Queues {
    requested: Option<MessageAccess>,
    pub open: bool,
    task: Option<String>,
    messages: Option<MessagesReply>,
    reload: bool,
    drafts: HashMap<(String, bool), DraftEditor>,
    review: Option<Confirmation>,
    pub(super) stopping: Option<(String, String)>,
}

fn stop_present(snapshot: &Snapshot, id: &str, token: &str) -> bool {
    snapshot
        .view
        .active
        .iter()
        .any(|entry| entry.task_id == id && entry.run_token.0 == token)
}

fn method_allowed(card: &Card, method: &str) -> bool {
    card.allowed_actions.iter().any(|name| name == method)
}

fn preview_command(request: &Preview, plan: &Plan) -> Result<Command, &'static str> {
    let method = request.action.as_deref().ok_or(DENIED)?;
    if plan.task_id != request.task_id
        || plan.project_id != request.project_id
        || plan.revision.map(|value| value.0) != Some(request.expected_revision.0)
        || plan.preview_id.is_empty()
        || !plan
            .allowed_actions
            .as_ref()
            .is_some_and(|actions| actions.iter().any(|name| name == method))
    {
        return Err(CHANGED);
    }
    let project_id = request.project_id.clone();
    let task_id = request.task_id.clone();
    let expected_revision = request.expected_revision;
    let operation_id = OperationId(Uuid::new_v4());
    let preview_id = plan.preview_id.clone();
    let rules_revision = plan.rules_revision;
    Ok(match method {
        "queue.enqueue" => Command::QueueEnqueue(QueueEnqueue {
            project_id,
            task_id,
            expected_revision,
            operation_id,
            rules_revision,
            preview_id,
            instructions: request.instructions.clone(),
        }),
        "queue.resume" => Command::QueueResume(QueueResume {
            project_id,
            task_id,
            expected_revision,
            operation_id,
            rules_revision,
            preview_id,
        }),
        "messages.enqueue" => Command::MessagesEnqueue(MessagesEnqueue {
            project_id,
            task_id,
            expected_revision,
            operation_id,
            rules_revision,
            preview_id,
            instructions: request.instructions.clone().ok_or(DENIED)?,
        }),
        "messages.edit" => Command::MessagesEdit(MessagesEdit {
            project_id,
            task_id,
            expected_revision,
            operation_id,
            rules_revision,
            preview_id,
            instructions: request.instructions.clone().ok_or(DENIED)?,
            index: request.index.ok_or(DENIED)?,
        }),
        "messages.resume" => Command::MessagesResume(MessagesResume {
            project_id,
            task_id,
            expected_revision,
            operation_id,
            rules_revision,
            preview_id,
        }),
        _ => return Err(DENIED),
    })
}

impl Queues {
    pub(super) fn has_drafts(&self, cx: &App) -> bool {
        self.drafts
            .values()
            .any(|draft| !draft.editor.read(cx).text(cx).is_empty())
    }
    fn current(&self, card: &Card) -> Option<&MessagesReply> {
        if self.requested.as_ref() != Some(&MessageAccess::from(card)) {
            return None;
        }
        self.messages
            .as_ref()
            .filter(|reply| reply.task_id == card.task_id && reply.revision.0 == card.revision.0)
    }
    fn permits(&self, card: &Card, method: &str) -> bool {
        allowed(card, method)
            && self
                .current(card)
                .is_some_and(|reply| reply.allowed_actions.iter().any(|name| name == method))
    }
    fn reset(&mut self) {
        self.requested = None;
        self.reload = false;
        self.task = None;
        self.review = None;
        self.messages = None;
    }
    fn accepted(&mut self, command: &Command, text: &str, cx: &App) {
        let key = match command {
            Command::MessagesEdit(edit) => Some((edit.task_id.clone(), true)),
            Command::MessagesEnqueue(add) => Some((add.task_id.clone(), true)),
            Command::QueueEnqueue(add) => Some((add.task_id.clone(), false)),
            Command::Stop(stop) => {
                self.stopping = Some((stop.task_id.clone(), stop.run_token.0.clone()));
                None
            }
            _ => None,
        };
        if let Some(key) = key
            && self
                .drafts
                .get(&key)
                .is_some_and(|draft| draft.editor.read(cx).text(cx) == text)
        {
            self.drafts.remove(&key);
        }
        self.reset();
    }
}

impl Board {
    pub(super) fn refresh_messages(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.queues.open {
            return;
        }
        let Some(snapshot) = self.snapshot(cx) else {
            self.queues.reload = self.queues.task.is_some();
            self.queues.messages = None;
            return;
        };
        let Some(id) = self.queues.task.clone() else {
            return;
        };
        let Some(card) = snapshot.view.tasks.iter().find(|card| card.task_id == id) else {
            self.queues.messages = None;
            self.queues.reload = true;
            return;
        };
        if !snapshot.messages || !allowed(card, "messages.list") {
            self.queues.messages = None;
            self.queues.reload = true;
            return;
        }
        if self.queues.reload || self.queues.requested.as_ref() != Some(&MessageAccess::from(card))
        {
            self.queues.reload = false;
            self.queues.messages = None;
            let command = Command::Messages(snapshot.view.project_id.clone(), id);
            if let Err(message) = self.send_queue(snapshot, command, String::new(), cx) {
                self.message = Some(message);
            }
        }
    }

    pub(super) fn observe_queues(&mut self, cx: &App) {
        let snapshot = self.snapshot(cx);
        if self.queues.review.as_ref().is_some_and(|review| {
            snapshot
                .as_ref()
                .is_none_or(|now| !Arc::ptr_eq(&review.snapshot, now))
        }) {
            self.queues.review = None;
            self.message = Some(CHANGED);
        }
        if let Some(snapshot) = snapshot
            && let Some((id, token)) = &self.queues.stopping
            && !stop_present(&snapshot, id, token)
        {
            self.queues.stopping = None;
            self.message = Some("Stop request completed");
        }
    }

    pub(super) fn queue_receipt(&mut self, command: &Command, text: &str, cx: &App) {
        self.queues.accepted(command, text, cx);
        self.observe_queues(cx);
    }

    fn message_snapshot(
        &self,
        original: &Snapshot,
        list: &MessagesReply,
        cx: &App,
    ) -> Option<Arc<Snapshot>> {
        let now = self.snapshot(cx)?;
        let requested = self.queues.requested.as_ref()?;
        if !self.queues.open
            || !now.messages
            || now.generation != original.generation
            || original.view.project_id != list.project_id
            || list.project_id != now.view.project_id
            || self.queues.task.as_ref() != Some(&list.task_id)
            || requested.task != list.task_id
            || requested.revision != list.revision.0
        {
            return None;
        }
        let card = now
            .view
            .tasks
            .iter()
            .find(|card| card.task_id == list.task_id)?;
        (allowed(card, "messages.list") && *requested == MessageAccess::from(card)).then_some(now)
    }

    pub(super) fn send_queue(
        &mut self,
        snapshot: Arc<Snapshot>,
        command: Command,
        text: String,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.recovery.is_some() && !matches!(command, Command::Messages(..)) {
            return Err("Review the task in Hub before retrying");
        }
        let session = self.source.read(cx).session.as_ref().ok_or(DENIED)?;
        if let Command::Messages(_, id) = &command {
            let card = snapshot
                .view
                .tasks
                .iter()
                .find(|card| card.task_id == *id)
                .ok_or(CHANGED)?;
            self.queues.messages = None;
            self.queues.requested = Some(MessageAccess::from(card));
            self.queues.reload = false;
        }
        let future = session.submit(snapshot.clone(), command.clone());
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let mut reply = future.await;
            // A lease can start and end during messages.list without changing the subscription cursor.
            for delay in [150, 500] {
                let Ok(Response::Messages(list)) = &reply else {
                    break;
                };
                let mismatch = this.read_with(cx, |this, cx| {
                    this.message_snapshot(&snapshot, list, cx).is_some()
                        && this
                            .queues
                            .requested
                            .as_ref()
                            .is_some_and(|access| !access.matches_reply(list))
                });
                if !matches!(mismatch, Ok(true)) {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(delay))
                    .await;
                let next = this.read_with(cx, |this, cx| {
                    let current = this.message_snapshot(&snapshot, list, cx)?;
                    let session = this.source.read(cx).session.as_ref()?;
                    Some(session.submit(current, command.clone()))
                });
                let Ok(Some(next)) = next else { break };
                reply = next.await;
            }
            this.update(cx, |this, cx| {
                this.busy = false;
                this.message = match reply {
                    Ok(Response::Messages(list)) => {
                        if this.message_snapshot(&snapshot, &list, cx).is_some() {
                            this.queues.reload = false;
                            this.queues.messages = Some(list);
                            None
                        } else {
                            if this
                                .snapshot(cx)
                                .is_some_and(|now| now.generation != snapshot.generation)
                            {
                                this.queues.reload = true;
                            }
                            Some(CHANGED)
                        }
                    }
                    Ok(Response::Plan(plan, execution)) => {
                        if let Command::Preview(request) = &command
                            && this
                                .snapshot(cx)
                                .is_some_and(|now| Arc::ptr_eq(&now, &snapshot))
                            && let Ok(write) = preview_command(request, &plan)
                        {
                            let all = if matches!(write, Command::MessagesResume(_)) {
                                this.queues
                                    .messages
                                    .as_ref()
                                    .map(|list| list.messages.clone())
                                    .unwrap_or_default()
                            } else {
                                vec![]
                            };
                            this.queues.review = Some(Confirmation {
                                execution,
                                snapshot,
                                command: write,
                                plan: Some(plan),
                                text,
                                all,
                            });
                            None
                        } else {
                            Some(CHANGED)
                        }
                    }
                    Ok(Response::Receipt(receipt))
                        if command.confirms(&receipt, &snapshot.view.project_id) =>
                    {
                        this.queue_receipt(&command, &text, cx);
                        match command {
                            Command::Stop(_) => Some(if this.queues.stopping.is_some() {
                                "Waiting for task to stop"
                            } else {
                                "Stop request completed"
                            }),
                            Command::Approve(_) | Command::Answer(_) => {
                                this.inbox = None;
                                Some("Response accepted by Hub")
                            }
                            Command::Archive(_) => Some("Task updated in archive"),
                            _ => Some("Queue updated"),
                        }
                    }
                    Ok(Response::Receipt(_)) if matches!(command, Command::Archive(_)) => {
                        this.recovery = Some(Recovery {
                            replaced: None,
                            command,
                            text,
                            error: Kind::OutcomeUnknown,
                        });
                        Some(UNVERIFIED_ARCHIVE)
                    }
                    Ok(_) => Some("Hub request failed"),
                    Err(error) => {
                        if command.operation().is_some()
                            && matches!(error, Kind::OutcomeUnknown | Kind::OperationConflict)
                        {
                            this.recovery = Some(Recovery {
                                replaced: None,
                                command,
                                text,
                                error,
                            });
                        }
                        if error == Kind::StaleRevision && this.queues.messages.is_some() {
                            this.queues.reload = true;
                            this.queues.messages = None;
                        }
                        Some(if matches!(error, Kind::AlreadyResolved | Kind::Expired) {
                            "Decision unavailable or expired"
                        } else {
                            reason(error)
                        })
                    }
                };
                this.refresh_messages(cx);
                cx.notify()
            })
            .log_err();
        })
        .detach();
        Ok(())
    }

    pub(super) fn queue_action(
        &mut self,
        action: ButtonAction,
        snapshot: Arc<Snapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        use ButtonAction as B;
        self.root.focus(window, cx);
        self.route.scroll.set_offset(Default::default());
        let project_id = snapshot.view.project_id.clone();
        let operation_id = OperationId(Uuid::new_v4());
        match action {
            B::Show => {
                self.queues.reset();
                self.queues.open = true;
                return Ok(());
            }
            B::Cancel => {
                self.queues.review = None;
                return Ok(());
            }
            B::Back => {
                if self.queues.review.take().is_none() {
                    self.queues.open = self.queues.task.is_some();
                    self.queues.reset();
                }
                return Ok(());
            }
            B::Confirm => {
                let review = self
                    .queues
                    .review
                    .take()
                    .filter(|review| Arc::ptr_eq(&review.snapshot, &snapshot))
                    .ok_or(CHANGED)?;
                return self.send_queue(snapshot, review.command, review.text, cx);
            }
            B::Stop(ref id, revision, ref token) => {
                if !snapshot.view.tasks.iter().any(|card| {
                    card.task_id == *id
                        && card.revision.0 == revision
                        && allowed(card, "tasks.stop")
                }) || !stop_present(&snapshot, id, token)
                    || self.queues.stopping.is_some()
                {
                    return Err("Active run changed");
                }
                let command = Command::Stop(Stop {
                    project_id,
                    task_id: id.clone(),
                    expected_revision: Counter(revision),
                    operation_id,
                    run_token: RunToken(token.clone()),
                });
                self.queues.review = Some(Confirmation {
                    snapshot,
                    command,
                    execution: None,
                    plan: None,
                    text: String::new(),
                    all: vec![],
                });
                return Ok(());
            }
            B::Archive(ref id, revision, archived) => {
                if !snapshot.view.tasks.iter().any(|card| {
                    card.task_id == *id
                        && card.revision.0 == revision
                        && card.archived != archived
                        && method_allowed(card, "tasks.archive")
                }) {
                    return Err(CHANGED);
                }
                let command = Command::Archive(Archive {
                    project_id,
                    task_id: id.clone(),
                    expected_revision: Counter(revision),
                    operation_id,
                    archived,
                });
                self.queues.review = Some(Confirmation {
                    snapshot,
                    command,
                    execution: None,
                    plan: None,
                    text: String::new(),
                    all: vec![],
                });
                return Ok(());
            }
            B::Task(ref id) => {
                self.queues.reset();
                self.queues.task = Some(id.clone());
            }
            _ => {}
        }
        let task_id = self.queues.task.clone().ok_or(DENIED)?;
        let card = snapshot
            .view
            .tasks
            .iter()
            .find(|card| card.task_id == task_id)
            .ok_or(CHANGED)?;
        let expected_revision = card.revision;
        if matches!(action, B::Task(_) | B::Refresh) {
            for messages in [true, false] {
                self.queues
                    .drafts
                    .entry((task_id.clone(), messages))
                    .or_insert_with(|| DraftEditor {
                        origin: None,
                        editor: field(
                            if messages {
                                "Message text"
                            } else {
                                "Continuation instructions"
                            },
                            2,
                            window,
                            cx,
                        ),
                    });
            }
            if snapshot.messages && allowed(card, "messages.list") {
                return self.send_queue(
                    snapshot,
                    Command::Messages(project_id, task_id),
                    String::new(),
                    cx,
                );
            }
            return Ok(());
        }
        let mut instructions = None;
        let mut index = None;
        let key = (task_id.clone(), true);
        let method = match action {
            B::Edit(position, revision) if revision == expected_revision.0 => {
                let list = self.queues.current(card).ok_or(CHANGED)?;
                let original = list.messages.get(position).ok_or(CHANGED)?.clone();
                let draft = self.queues.drafts.get_mut(&key).ok_or(CHANGED)?;
                if draft.editor.read(cx).text(cx)
                    != draft
                        .origin
                        .as_ref()
                        .map_or("", |origin| origin.original.as_str())
                {
                    return Err("Message changed. Compare before saving");
                }
                draft.origin = Some(Origin {
                    revision: expected_revision.0,
                    index: position,
                    original: original.clone(),
                });
                draft
                    .editor
                    .update(cx, |editor, cx| editor.set_text(original, window, cx));
                draft.editor.focus_handle(cx).focus(window, cx);
                return Ok(());
            }
            B::Recheck => {
                let origin = self
                    .queues
                    .drafts
                    .get(&key)
                    .and_then(|draft| draft.origin.as_ref())
                    .ok_or(CHANGED)?;
                let list = self.queues.current(card).ok_or(CHANGED)?;
                let mut matches = list
                    .messages
                    .iter()
                    .enumerate()
                    .filter(|(_, value)| **value == origin.original);
                let (position, original) = matches.next().ok_or(CHANGED)?;
                if matches.next().is_some() {
                    return Err(CHANGED);
                }
                let origin = Origin {
                    revision: expected_revision.0,
                    index: position,
                    original: original.clone(),
                };
                self.queues.drafts.get_mut(&key).ok_or(CHANGED)?.origin = Some(origin);
                return Ok(());
            }
            B::CopyContinuation | B::DiscardContinuation => {
                let key = (task_id.clone(), false);
                let draft = self.queues.drafts.get(&key).ok_or(CHANGED)?;
                if action == B::CopyContinuation {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        draft.editor.read(cx).text(cx),
                    ));
                } else {
                    self.queues.drafts.insert(
                        key,
                        DraftEditor {
                            origin: None,
                            editor: field("Continuation instructions", 2, window, cx),
                        },
                    );
                }
                return Ok(());
            }
            B::Copy | B::Discard | B::AsNew => {
                let draft = self.queues.drafts.get_mut(&key).ok_or(CHANGED)?;
                if action == B::Copy {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        draft.editor.read(cx).text(cx),
                    ))
                } else {
                    draft.origin = None;
                    if action == B::Discard {
                        draft.editor = field("Message text", 2, window, cx);
                    }
                }
                return Ok(());
            }
            B::Save | B::MessageInput => {
                let draft = self.queues.drafts.get(&key).ok_or(CHANGED)?;
                instructions = Some(draft.editor.read(cx).text(cx));
                if let Some(origin) = &draft.origin {
                    if expected_revision.0 != origin.revision
                        || self
                            .queues
                            .current(card)
                            .and_then(|list| list.messages.get(origin.index))
                            != Some(&origin.original)
                    {
                        return Err(CHANGED);
                    }
                    index = Some(origin.index);
                    "messages.edit"
                } else {
                    "messages.enqueue"
                }
            }
            B::Enqueue | B::ContinuationInput
                if !snapshot.configured_context && !snapshot.missing_policy =>
            {
                if attempt_count(&snapshot, card) >= 32 {
                    return Err(LIMIT);
                }
                if attempt_count(&snapshot, card) > 0 {
                    instructions = Some(
                        self.queues
                            .drafts
                            .get(&(task_id.clone(), false))
                            .ok_or(CHANGED)?
                            .editor
                            .read(cx)
                            .text(cx),
                    );
                }
                "queue.enqueue"
            }
            B::ResumeRun => "queue.resume",
            B::ResumeMessages => "messages.resume",
            B::Move(index, to, revision)
                if revision == expected_revision.0
                    && self.queues.permits(card, "messages.move") =>
            {
                let command = Command::MessagesMove(MessagesMove {
                    project_id,
                    task_id,
                    expected_revision,
                    operation_id,
                    index,
                    to,
                });
                return self.send_queue(snapshot, command, String::new(), cx);
            }
            B::Remove(index, revision)
                if revision == expected_revision.0
                    && self.queues.permits(card, "messages.remove") =>
            {
                let command = Command::MessagesRemove(MessagesRemove {
                    project_id,
                    task_id,
                    expected_revision,
                    operation_id,
                    index,
                });
                return self.send_queue(snapshot, command, String::new(), cx);
            }
            B::Dequeue if allowed(card, "queue.dequeue") => {
                let command = Command::QueueDequeue(QueueDequeue {
                    project_id,
                    task_id,
                    expected_revision,
                    operation_id,
                });
                return self.send_queue(snapshot, command, String::new(), cx);
            }
            _ => return Err(DENIED),
        };
        if !allowed(card, method)
            || method.starts_with("messages.") && !self.queues.permits(card, method)
        {
            return Err(CHANGED);
        }
        if let Some(text) = &instructions {
            if text.trim().is_empty() {
                return Err("Enter task instructions");
            }
            if text.len() > 16384 {
                return Err("Instructions exceed 16,384 UTF-8 bytes");
            }
        }
        let text = instructions.clone().unwrap_or_default();
        let request = Preview {
            project_id,
            task_id,
            expected_revision,
            action: Some(method.into()),
            instructions,
            index,
            run: None,
        };
        self.send_queue(snapshot, Command::Preview(request), text, cx)
    }
}

impl Board {
    pub(super) fn render_queues(
        &self,
        snapshot: &Snapshot,
        route: &mut Route<Control>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        use ButtonAction as B;
        let label = |text| UiLanguage::label(cx, text);
        let mut body = v_flex().flex_none().gap_2();
        macro_rules! button {
            ($control:expr,$name:expr) => {{
                let id = ("hub-queue", route.stops.len());
                body = body.child(route.button(
                    Control::Queue($control),
                    Button::new(id, label($name)),
                    window,
                    cx,
                ));
            }};
        }
        button!(
            B::Back,
            if self.queues.task.is_some() {
                "Run queue"
            } else {
                "Back to tasks"
            }
        );
        if let Some(review) = &self.queues.review {
            if !std::ptr::eq(snapshot, review.snapshot.as_ref()) {
                return body.child(Label::new(label(CHANGED)));
            }
            let (task, confirm) = match &review.command {
                Command::Stop(stop) => (&stop.task_id, "Confirm stop"),
                Command::Archive(archive) => (
                    &archive.task_id,
                    if archive.archived {
                        "Archive task"
                    } else {
                        "Restore task"
                    },
                ),
                Command::QueueEnqueue(value) => (&value.task_id, "Add to queue"),
                Command::QueueResume(value) => (&value.task_id, "Resume queue"),
                Command::MessagesEnqueue(value) => (&value.task_id, "Add message"),
                Command::MessagesEdit(value) => (&value.task_id, "Save message"),
                Command::MessagesResume(value) if snapshot.configured_context => {
                    body = body.child(div().w_full().text_sm().child(label(HEAD_ONLY)));
                    (&value.task_id, "Confirm first message")
                }
                Command::MessagesResume(value) => (&value.task_id, "Confirm entire queue"),
                _ => return body.child(Label::new(label(DENIED))),
            };
            if let Some(card) = snapshot
                .view
                .tasks
                .iter()
                .find(|card| card.task_id == *task)
            {
                body = body.child(Label::new(format!(
                    "#{task} {} · {} {}",
                    card.title,
                    label("Revision"),
                    card.revision.0
                )));
            }
            if let Some(plan) = &review.plan {
                body = body
                    .child(Label::new(label("Plan preview")).color(Color::Accent))
                    .child(div().w_full().text_sm().child(plan_details(
                        plan,
                        review.execution.as_deref(),
                        matches!(UiLanguage::current(cx), UiLanguage::Russian),
                    )));
                if let Some(reason) = plan.wait_reason.as_deref() {
                    body = body.child(
                        Label::new(waiting_label(
                            QueueState::Waiting,
                            reason,
                            plan.occupied_by.as_deref(),
                            &snapshot.view,
                            cx,
                        ))
                        .color(Color::Warning),
                    );
                }
                body = body.child(Label::new(plan.prompt.clone()));
            }
            for (index, text) in review.all.iter().enumerate() {
                body = body.child(Label::new(format!("{}. {text}", index + 1)));
            }
            button!(B::Cancel, "Cancel");
            button!(B::Confirm, confirm);
            return body;
        }
        if let Some(id) = &self.queues.task {
            let Some(card) = snapshot.view.tasks.iter().find(|card| card.task_id == *id) else {
                return body.child(Label::new(label(CHANGED)));
            };
            body = body.child(Label::new(format!(
                "#{id} {} · {} {}",
                card.title,
                label("Revision"),
                card.revision.0
            )));
            let attempts = attempt_count(snapshot, card);
            let offered = allowed(card, "queue.enqueue") && attempts < 32;
            let enqueue = offered && !snapshot.configured_context && !snapshot.missing_policy;
            if snapshot.missing_policy {
                body = body.child(
                    div()
                        .text_sm()
                        .child(label(agent_hub::client::git_preview::MISSING_POLICY)),
                );
            } else if offered && snapshot.configured_context {
                body = body.child(div().text_sm().child(label(
                    "Open the task and review its target and agent before adding it to the queue.",
                )));
            }
            if let Some(draft) = self.queues.drafts.get(&(id.clone(), false))
                && ((enqueue && attempts > 0) || !draft.editor.read(cx).text(cx).is_empty())
            {
                body = body
                    .child(Label::new(label("Continuation instructions")))
                    .child(h_flex().flex_none().child(route.editor(
                        Control::Queue(B::ContinuationInput),
                        &draft.editor,
                        window,
                        cx,
                    )));
                if !enqueue {
                    body = body.child(
                        Label::new(label(if attempts >= 32 { LIMIT } else { DENIED }))
                            .color(Color::Warning),
                    );
                    button!(B::CopyContinuation, "Copy draft");
                    button!(B::DiscardContinuation, "Discard local draft");
                }
            }
            if enqueue {
                button!(B::Enqueue, "Add to queue");
            }
            if allowed(card, "queue.dequeue") {
                button!(B::Dequeue, "Remove from queue");
            }
            if !snapshot.missing_policy && allowed(card, "queue.resume") {
                button!(B::ResumeRun, "Resume queue");
            }
            if !snapshot.messages {
                return body.child(Label::new(label(
                    "Message access requires a separate grant",
                )));
            }
            let draft = self.queues.drafts.get(&(id.clone(), true));
            if !allowed(card, "messages.list")
                && draft.is_none_or(|draft| draft.editor.read(cx).text(cx).is_empty())
            {
                return body;
            }
            body = body.child(Label::new(label("Next messages")).color(Color::Accent));
            if allowed(card, "messages.list") {
                button!(B::Refresh, "Refresh messages");
            }
            let list = self.queues.current(card);
            if let Some(list) = list {
                if list.paused {
                    body = body.child(Label::new(label("Paused")).color(Color::Warning));
                } else if list.allowed_actions.is_empty()
                    && snapshot
                        .view
                        .active
                        .iter()
                        .any(|active| active.task_id == *id && active.run.is_none())
                {
                    body = body.child(Label::new(label("Preparing run")).color(Color::Accent));
                }
                if list.messages.is_empty() {
                    body = body.child(Label::new(label("No queued messages")));
                }
                for (index, text) in list.messages.iter().enumerate() {
                    body = body.child(Label::new(format!("{}. {text}", index + 1)));
                    if self.queues.permits(card, "messages.edit") {
                        button!(B::Edit(index, list.revision.0), "Edit message");
                    }
                    if self.queues.permits(card, "messages.move") {
                        if index > 0 {
                            button!(B::Move(index, index - 1, list.revision.0), "Move up");
                        }
                        if index + 1 < list.messages.len() {
                            button!(B::Move(index, index + 1, list.revision.0), "Move down");
                        }
                    }
                    if self.queues.permits(card, "messages.remove") {
                        button!(B::Remove(index, list.revision.0), "Remove message");
                    }
                }
            } else {
                body = body.child(Label::new(label(CHANGED)).color(Color::Warning));
            }
            if let Some(draft) = draft {
                let stale = draft
                    .origin
                    .as_ref()
                    .is_some_and(|origin| origin.revision != card.revision.0);
                if let Some(origin) = &draft.origin {
                    body = body.child(Label::new(format!(
                        "{} {} · {}",
                        label("Edit message"),
                        origin.index + 1,
                        origin.original
                    )));
                    if stale {
                        body = body.child(
                            Label::new(label("Message changed. Compare before saving"))
                                .color(Color::Warning),
                        );
                        button!(B::Recheck, "Recheck message");
                        button!(B::AsNew, "Send as new message");
                    }
                }
                body = body.child(h_flex().flex_none().child(route.editor(
                    Control::Queue(B::MessageInput),
                    &draft.editor,
                    window,
                    cx,
                )));
                if !stale
                    && self.queues.permits(
                        card,
                        if draft.origin.is_some() {
                            "messages.edit"
                        } else {
                            "messages.enqueue"
                        },
                    )
                {
                    button!(
                        B::Save,
                        if draft.origin.is_some() {
                            "Save message"
                        } else {
                            "Add message"
                        }
                    );
                } else if attempt_count(snapshot, card) + list.map_or(0, |list| list.messages.len())
                    >= 32
                {
                    body = body.child(Label::new(label(LIMIT)));
                }
                button!(B::Copy, "Copy draft");
                button!(B::Discard, "Discard local draft");
            }
            if self.queues.permits(card, "messages.resume") {
                if snapshot.configured_context {
                    body = body.child(div().w_full().text_sm().child(label(HEAD_ONLY)));
                    button!(B::ResumeMessages, "Review first message");
                } else {
                    button!(B::ResumeMessages, "Review entire queue");
                }
            }
            return body;
        }
        body = body.child(Label::new(label("Run queue")).color(Color::Accent));
        for (index, item) in snapshot.view.queue.iter().enumerate() {
            body = body.child(Label::new(format!(
                "{}. #{} · {}",
                index + 1,
                item.task_id,
                queued_label(item, &snapshot.view, cx)
            )));
        }
        for card in ordered(&snapshot.view.tasks, self.archive, "") {
            let id = &card.task_id;
            body = body.child(Label::new(format!("#{id} {}", card.title)).color(Color::Accent));
            if allowed(card, "tasks.stop") && self.queues.stopping.is_none() {
                for active in snapshot
                    .view
                    .active
                    .iter()
                    .filter(|entry| entry.task_id == *id)
                {
                    button!(
                        B::Stop(id.clone(), card.revision.0, active.run_token.0.clone()),
                        "Stop task"
                    );
                }
            }
            if method_allowed(card, "tasks.archive") {
                button!(
                    B::Archive(id.clone(), card.revision.0, !card.archived),
                    if card.archived {
                        "Restore task"
                    } else {
                        "Archive task"
                    }
                );
            }
            if card
                .allowed_actions
                .iter()
                .any(|name| name.starts_with("queue.") || name == "messages.list")
                || self.queues.drafts.keys().any(|(task, _)| task == id)
            {
                button!(B::Task(id.clone()), "Queue details");
            }
        }
        body
    }
}

#[test]
fn message_access_follows_actions_at_the_same_revision() -> anyhow::Result<()> {
    let mut card: Card = serde_json::from_value(serde_json::json!({
        "task_id":"a","revision":"1","title":"Test","status":"planned","archived":false,
        "allowed_actions":["messages.list"]
    }))?;
    let read = MessageAccess::from(&card);
    card.allowed_actions.push("queue.enqueue".into());
    assert!(read == MessageAccess::from(&card));
    card.allowed_actions.push("messages.enqueue".into());
    let write = MessageAccess::from(&card);
    assert!(read != write);
    card.allowed_actions.reverse();
    assert!(write == MessageAccess::from(&card));
    card.allowed_actions
        .retain(|name| name != "messages.enqueue");
    assert!(write != MessageAccess::from(&card));
    Ok(())
}

#[test]
fn stop_targets_old_token() -> anyhow::Result<()> {
    let mut snapshot = decision_snapshot()?;
    assert!(stop_present(&snapshot, "1", "old"));
    let active = snapshot
        .view
        .active
        .first_mut()
        .ok_or_else(|| anyhow::anyhow!("missing attempt"))?;
    active.run_token.0 = "new".into();
    assert!(!stop_present(&snapshot, "1", "old"));
    assert!(stop_present(&snapshot, "1", "new"));
    assert!(!stop_present(&snapshot, "2", "new"));
    Ok(())
}
