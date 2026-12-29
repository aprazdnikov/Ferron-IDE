use super::super::journal::{Action as JournalAction, Record, Store};
use super::{Connection, Phase, Session, Snapshot, Step, Worker, wire::*};
use std::sync::Arc;

#[derive(Clone)]
pub enum Command {
    Rules(context::RulesQuery),
    Context(Box<context::ContextPreview>),
    ReviewSelection(Box<context::ConfirmPreview>),
    ReviewQueue(Box<context::EnqueuePreview>),
    QueueSelection(Box<context::ConfirmEnqueue>),
    StartSelection(Box<context::ConfirmStart>),
    Messages(ProjectId, String),
    QueueEnqueue(QueueEnqueue),
    QueueDequeue(QueueDequeue),
    QueueResume(QueueResume),
    MessagesEnqueue(MessagesEnqueue),
    MessagesEdit(MessagesEdit),
    MessagesRemove(MessagesRemove),
    MessagesMove(MessagesMove),
    MessagesResume(MessagesResume),
    Approve(Approve),
    Answer(Answer),
    Stop(Stop),
    Archive(Archive),
    Get(GetTask),
    Copies(Worktrees),
    Create(Create),
    CreateFromEditor(Create),
    Edit(Edit),
    Preview(Preview),
    Start(Start),
    Retry(Retry),
    Resume(Resume),
    Lookup(OperationGet),
    LookupCreation(OperationGet),
}

pub enum Response {
    Rules(context::Rules),
    Context(Box<context::ContextPlan>),
    Messages(MessagesReply),
    Details(GetTaskReply),
    Copies(WorktreesReply),
    Plan(Plan, Option<Box<(g06::Execution, String)>>),
    Receipt(Receipt),
}

pub fn unexpired(pending: &Pending) -> bool {
    chrono::DateTime::parse_from_rfc3339(&pending.deadline).is_ok_and(|deadline| {
        deadline > chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
    })
}

fn matches_explicit_options(options: Option<&TaskOptions>, execution: &g06::Execution) -> bool {
    options.is_none_or(|options| {
        [
            (&options.mode, &execution.mode),
            (&options.model, &execution.model),
            (&options.effort, &execution.effort),
        ]
        .into_iter()
        .all(|(requested, actual)| requested.is_none() || requested == actual)
    })
}

#[test]
fn followup_preserves_explicit_options_and_inherits_unset_fields() -> anyhow::Result<()> {
    let execution: g06::Execution = serde_json::from_value(serde_json::json!({
        "agent":"codex","cli":"/test/codex","policy":"configured","approval":"provider",
        "model":"local","mode":"workspace-write/on-request","effort":"high",
        "network":true,"checks":[],"workspace":"workspace","source_writable":true
    }))?;
    let mut options = TaskOptions {
        mode: None,
        model: None,
        effort: None,
    };
    assert!(matches_explicit_options(None, &execution));
    assert!(matches_explicit_options(Some(&options), &execution));
    options.model = Some("different".into());
    assert!(!matches_explicit_options(Some(&options), &execution));
    options.model = execution.model.clone();
    options.mode = Some("workspace-write/never".into());
    assert!(!matches_explicit_options(Some(&options), &execution));
    options.mode = execution.mode.clone();
    assert!(matches_explicit_options(Some(&options), &execution));
    options.effort = Some("low".into());
    assert!(!matches_explicit_options(Some(&options), &execution));
    options.effort = execution.effort.clone();
    assert!(matches_explicit_options(Some(&options), &execution));
    let mut missing = execution;
    missing.effort = None;
    assert!(!matches_explicit_options(Some(&options), &missing));
    Ok(())
}

impl Command {
    fn record(&self) -> Option<Record> {
        use JournalAction as A;
        let id = self.operation()?.0;
        let record = match self {
            Self::Create(v) | Self::CreateFromEditor(v) => Record::new(id, A::Create, &v.title, 0),
            Self::QueueSelection(v) => Record::new(
                id,
                A::QueueEnqueue,
                &v.enqueue.task_id,
                v.enqueue.expected_revision.0,
            ),
            Self::StartSelection(v) => {
                Record::new(id, A::Start, &v.start.task_id, v.start.expected_revision.0)
            }
            Self::Archive(v) => Record::new(id, A::Archive, &v.task_id, v.expected_revision.0)
                .version(if v.archived { "archive" } else { "restore" }.into()),
            Self::Approve(v) => {
                Record::new(id, A::Decision, &v.task_id, v.expected_revision.0).run(&v.run_token.0)
            }
            Self::Answer(v) => {
                Record::new(id, A::Question, &v.task_id, v.expected_revision.0).run(&v.run_token.0)
            }
            Self::Stop(v) => Record::new(id, A::TaskStop, &v.task_id, v.expected_revision.0),
            Self::Start(v) => Record::new(id, A::Start, &v.task_id, v.expected_revision.0),
            Self::Edit(v) => Record::new(id, A::Edit, &v.task_id, v.expected_revision.0),
            Self::Retry(v) => Record::new(id, A::Retry, &v.task_id, v.expected_revision.0),
            Self::Resume(v) => Record::new(id, A::Resume, &v.task_id, v.expected_revision.0),
            Self::QueueEnqueue(v) => {
                Record::new(id, A::QueueEnqueue, &v.task_id, v.expected_revision.0)
            }
            Self::QueueResume(v) => {
                Record::new(id, A::QueueResume, &v.task_id, v.expected_revision.0)
            }
            Self::QueueDequeue(v) => {
                Record::new(id, A::QueueDequeue, &v.task_id, v.expected_revision.0)
            }
            Self::MessagesEnqueue(v) => {
                Record::new(id, A::MessagesEnqueue, &v.task_id, v.expected_revision.0)
            }
            Self::MessagesMove(v) => {
                Record::new(id, A::MessagesMove, &v.task_id, v.expected_revision.0)
            }
            Self::MessagesEdit(v) => {
                Record::new(id, A::MessagesEdit, &v.task_id, v.expected_revision.0)
            }
            Self::MessagesRemove(v) => {
                Record::new(id, A::MessagesRemove, &v.task_id, v.expected_revision.0)
            }
            Self::MessagesResume(v) => {
                Record::new(id, A::MessagesResume, &v.task_id, v.expected_revision.0)
            }
            _ => return None,
        };
        Some(record)
    }
    pub fn operation(&self) -> Option<OperationId> {
        match self {
            Self::QueueEnqueue(value) => Some(value.operation_id.clone()),
            Self::QueueDequeue(value) => Some(value.operation_id.clone()),
            Self::QueueResume(value) => Some(value.operation_id.clone()),
            Self::MessagesEnqueue(value) => Some(value.operation_id.clone()),
            Self::MessagesEdit(value) => Some(value.operation_id.clone()),
            Self::MessagesRemove(value) => Some(value.operation_id.clone()),
            Self::MessagesMove(value) => Some(value.operation_id.clone()),
            Self::MessagesResume(value) => Some(value.operation_id.clone()),
            Self::Approve(value) => Some(value.operation_id.clone()),
            Self::Answer(value) => Some(value.operation_id.clone()),
            Self::Stop(value) => Some(value.operation_id.clone()),
            Self::Archive(value) => Some(value.operation_id.clone()),
            Self::Messages(..)
            | Self::Rules(_)
            | Self::Context(_)
            | Self::ReviewSelection(_)
            | Self::ReviewQueue(_)
            | Self::Get(_)
            | Self::Copies(_)
            | Self::Preview(_)
            | Self::Lookup(_)
            | Self::LookupCreation(_) => None,
            Self::Create(value) | Self::CreateFromEditor(value) => Some(value.operation_id.clone()),
            Self::Edit(value) => Some(value.operation_id.clone()),
            Self::QueueSelection(value) => Some(value.enqueue.operation_id.clone()),
            Self::StartSelection(value) => Some(value.start.operation_id.clone()),
            Self::Start(value) => Some(value.operation_id.clone()),
            Self::Retry(value) => Some(value.operation_id.clone()),
            Self::Resume(value) => Some(value.operation_id.clone()),
        }
    }

    pub fn receipt_permitted(&self, snapshot: &Snapshot) -> bool {
        match self {
            Self::Approve(_) | Self::Answer(_) => snapshot.interactions,
            Self::MessagesEdit(_)
            | Self::MessagesEnqueue(_)
            | Self::MessagesMove(_)
            | Self::MessagesRemove(_)
            | Self::MessagesResume(_) => snapshot.writable && snapshot.messages,
            _ => snapshot.writable,
        }
    }

    pub fn confirms(&self, receipt: &Receipt, project: &ProjectId) -> bool {
        self.operation().as_ref() == Some(&receipt.operation_id)
            && receipt.project_id == *project
            && receipt
                .active
                .as_ref()
                .is_none_or(|active| active.task_id == receipt.task.task_id)
            && match self {
                Self::Create(create) | Self::CreateFromEditor(create) => {
                    receipt.task.revision.0 == 1
                        && receipt.task.title == create.title
                        && receipt.active.is_none()
                }
                Self::Edit(edit) => {
                    edit.task_id == receipt.task.task_id
                        && edit.expected_revision.0.checked_add(1) == Some(receipt.task.revision.0)
                }
                Self::QueueSelection(request) => {
                    request.enqueue.task_id == receipt.task.task_id
                        && receipt.active.is_none()
                        && request.enqueue.expected_revision.0.checked_add(1)
                            == Some(receipt.task.revision.0)
                }
                Self::StartSelection(request) => {
                    ({
                        let mut checked = request.start.clone();
                        checked.project_id = project.clone();
                        checked.check(receipt).is_ok()
                    }) && receipt.task.revision.0 > request.start.expected_revision.0
                }
                Self::Start(request) => {
                    ({
                        let mut checked = request.clone();
                        checked.project_id = project.clone();
                        checked.check(receipt).is_ok()
                    }) && receipt.task.revision.0 > request.expected_revision.0
                }
                Self::Approve(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::Answer(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::Stop(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::QueueEnqueue(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::QueueDequeue(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::QueueResume(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::MessagesEnqueue(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::MessagesEdit(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::MessagesRemove(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::MessagesMove(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }
                Self::MessagesResume(request) => {
                    let mut checked = request.clone();
                    checked.project_id = project.clone();
                    checked.check(receipt).is_ok()
                }

                Self::Retry(step) => step.task_id == receipt.task.task_id,
                Self::Resume(step) => step.task_id == receipt.task.task_id,
                Self::Archive(request) => {
                    request.task_id == receipt.task.task_id
                        && request.archived == receipt.task.archived
                }
                _ => false,
            }
    }

    fn permits_enqueue(snapshot: &Snapshot, task: &str) -> bool {
        cfg!(feature = "context-queue-test")
            && snapshot.enqueue_context
            && snapshot.view.tasks.iter().any(|card| {
                card.task_id == task
                    && card
                        .allowed_actions
                        .iter()
                        .any(|name| name == "queue.enqueue")
            })
    }

    fn valid_for(&self, snapshot: &Snapshot) -> bool {
        if snapshot.creation.is_some()
            && !(snapshot.configured_context && matches!(self, Self::Stop(_)))
            && !matches!(
                self,
                Self::Create(_)
                    | Self::Edit(_)
                    | Self::Get(_)
                    | Self::Lookup(_)
                    | Self::LookupCreation(_)
                    | Self::Answer(_)
                    | Self::Approve(_)
            )
        {
            return false;
        }
        if snapshot.configured_context
            && !(snapshot.creation.is_some() && matches!(self, Self::Create(_)))
            && matches!(
                self,
                Self::Create(_)
                    | Self::CreateFromEditor(_)
                    | Self::Start(_)
                    | Self::QueueEnqueue(_)
                    | Self::StartSelection(_)
                    | Self::QueueSelection(_)
            )
        {
            return false;
        }
        let decision = match self {
            Self::Approve(value) => Some((
                &value.project_id,
                &value.task_id,
                &value.request_id,
                &value.run_token,
                value.expected_revision,
                Decision::Approval,
            )),
            Self::Answer(value) => Some((
                &value.project_id,
                &value.task_id,
                &value.request_id,
                &value.run_token,
                value.expected_revision,
                Decision::Question,
            )),
            _ => None,
        };
        if let Some((project, task, request, token, revision, kind)) = decision {
            return snapshot.interactions
                && project == &snapshot.view.project_id
                && snapshot
                    .view
                    .active
                    .iter()
                    .any(|active| active.task_id == *task && active.run_token.0 == token.0)
                && snapshot.view.pending.iter().any(|item| {
                    item.task_id == *task
                        && item.request_id == *request
                        && item.kind == kind
                        && item.details_error.is_none()
                        && item.run_token.0 == token.0
                        && item.revision.is_some_and(|current| current.0 == revision.0)
                        && unexpired(item)
                });
        }
        let (id, revision, method, project) = match self {
            Self::Create(value) | Self::CreateFromEditor(value) => {
                return value.project_id == snapshot.view.project_id
                    && snapshot.project.confirmed
                    && snapshot.writable;
            }
            Self::Edit(value) => {
                if snapshot.creation.is_some() && value.options.is_some() {
                    return false;
                }
                (
                    &value.task_id,
                    value.expected_revision,
                    "tasks.edit",
                    &value.project_id,
                )
            }
            Self::Lookup(query) | Self::LookupCreation(query) => {
                return query.project_id == snapshot.view.project_id;
            }
            Self::Rules(request) => {
                return snapshot.writable
                    && snapshot.context
                    && snapshot.project.confirmed
                    && request.project_id == snapshot.view.project_id;
            }
            Self::ReviewQueue(query) => {
                return Self::permits_enqueue(snapshot, &query.preview.task_id)
                    && snapshot.confirm_context
                    && query.confirm_method == context::ConfirmMethod::Enqueue
                    && matches!(query.preview.sources.as_slice(), [source] if source.kind() == "selection")
                    && Self::Context(Box::new(query.preview.clone())).valid_for(snapshot);
            }
            Self::ReviewSelection(query) => {
                return cfg!(feature = "context-confirm-test")
                    && snapshot.confirm_context
                    && Self::Context(Box::new(query.preview.clone())).valid_for(snapshot);
            }
            Self::StartSelection(_) | Self::QueueSelection(_) => {
                let start = match self {
                    Self::StartSelection(request) => &request.start,
                    Self::QueueSelection(request)
                        if Self::permits_enqueue(snapshot, &request.enqueue.task_id) =>
                    {
                        &request.enqueue
                    }
                    _ => return false,
                };
                if !cfg!(feature = "context-confirm-test")
                    || !snapshot.confirm_context
                    || !snapshot.context
                    || !snapshot.writable
                    || !snapshot.project.confirmed
                    || !start.preview_id.starts_with("context:confirm:")
                    || snapshot
                        .view
                        .active
                        .iter()
                        .any(|run| run.task_id == start.task_id)
                    || snapshot
                        .view
                        .results
                        .iter()
                        .any(|run| run.task_id == start.task_id)
                {
                    return false;
                }
                (
                    &start.task_id,
                    start.expected_revision,
                    "tasks.preview",
                    &start.project_id,
                )
            }
            Self::Context(request) => {
                if !snapshot.writable
                    || !snapshot.project.confirmed
                    || !snapshot.context
                    || request.target.repository_id != snapshot.project.repository_id
                    || request.target.mode != "shared"
                    || request.target.base != "workspace"
                    || request.action != "start"
                    || request.agent != "fixture"
                    || request.options.mode.as_deref() != Some("offline")
                    || request.options.model.as_deref() != Some("scripted")
                    || request.options.effort.is_some()
                    || request.sources.is_empty()
                    || request
                        .sources
                        .iter()
                        .any(|source| source.validate().is_err())
                    || snapshot
                        .view
                        .results
                        .iter()
                        .any(|result| result.task_id == request.task_id)
                    || snapshot
                        .view
                        .active
                        .iter()
                        .any(|active| active.task_id == request.task_id)
                {
                    return false;
                }
                (
                    &request.task_id,
                    request.expected_revision,
                    "tasks.preview",
                    &request.project_id,
                )
            }
            Self::Messages(project, id) => {
                return snapshot.messages
                    && project == &snapshot.view.project_id
                    && snapshot.view.tasks.iter().any(|card| {
                        card.task_id == *id
                            && card
                                .allowed_actions
                                .iter()
                                .any(|action| action == "messages.list")
                    });
            }
            Self::Preview(request)
                if request.action.as_deref().is_some_and(|action| {
                    action.starts_with("messages.") || action.starts_with("queue.")
                }) =>
            {
                (
                    &request.task_id,
                    request.expected_revision,
                    request.action.as_deref().unwrap_or_default(),
                    &request.project_id,
                )
            }
            Self::Archive(request) => {
                return request.project_id == snapshot.view.project_id
                    && snapshot.view.tasks.iter().any(|card| {
                        card.task_id == request.task_id
                            && card.archived != request.archived
                            && card.revision.0 == request.expected_revision.0
                            && card
                                .allowed_actions
                                .iter()
                                .any(|action| action == "tasks.archive")
                    });
            }
            Self::Stop(request) => {
                if !snapshot.view.active.iter().any(|active| {
                    active.task_id == request.task_id && active.run_token.0 == request.run_token.0
                }) {
                    return false;
                }
                (
                    &request.task_id,
                    request.expected_revision,
                    "tasks.stop",
                    &request.project_id,
                )
            }
            Self::QueueEnqueue(request) => (
                &request.task_id,
                request.expected_revision,
                "queue.enqueue",
                &request.project_id,
            ),
            Self::QueueDequeue(request) => (
                &request.task_id,
                request.expected_revision,
                "queue.dequeue",
                &request.project_id,
            ),
            Self::QueueResume(request) => (
                &request.task_id,
                request.expected_revision,
                "queue.resume",
                &request.project_id,
            ),
            Self::MessagesEnqueue(request) => (
                &request.task_id,
                request.expected_revision,
                "messages.enqueue",
                &request.project_id,
            ),
            Self::MessagesEdit(request) => (
                &request.task_id,
                request.expected_revision,
                "messages.edit",
                &request.project_id,
            ),
            Self::MessagesRemove(request) => (
                &request.task_id,
                request.expected_revision,
                "messages.remove",
                &request.project_id,
            ),
            Self::MessagesMove(request) => (
                &request.task_id,
                request.expected_revision,
                "messages.move",
                &request.project_id,
            ),
            Self::MessagesResume(request) => (
                &request.task_id,
                request.expected_revision,
                "messages.resume",
                &request.project_id,
            ),
            _ => return true,
        };
        project == &snapshot.view.project_id
            && (!method.starts_with("messages.") || snapshot.messages)
            && snapshot.view.tasks.iter().any(|card| {
                card.task_id == *id
                    && !card.archived
                    && card.revision.0 == revision.0
                    && card.allowed_actions.iter().any(|action| action == method)
            })
    }

    fn permitted_launch(&self, hello: &hub_protocol::Welcome) -> bool {
        match self {
            // Working installations confirm a prepared plan through Stand::launch.
            Self::Start(_)
            | Self::StartSelection(_)
            | Self::QueueSelection(_)
            | Self::QueueEnqueue(_) => false,
            Self::Retry(_)
            | Self::Resume(_)
            | Self::QueueResume(_)
            | Self::MessagesEnqueue(_)
            | Self::MessagesResume(_) => {
                super::super::git_preview::effective_context(hello)
                    && hello
                        .capabilities
                        .iter()
                        .any(|name| name == "context.followup")
            }
            _ => true,
        }
    }

    fn accepts_followup(
        &self,
        enabled: bool,
        saved: Option<&(context::FollowupPreview, context::FollowupPlan)>,
    ) -> bool {
        let (project, task, revision, rules, id, method, instructions, run) = match self {
            Self::Retry(value) => (
                &value.project_id,
                &value.task_id,
                value.expected_revision,
                value.rules_revision,
                &value.preview_id,
                "tasks.retry",
                value.instructions.as_deref(),
                Some(value.run.get()),
            ),
            Self::Resume(value) => (
                &value.project_id,
                &value.task_id,
                value.expected_revision,
                value.rules_revision,
                &value.preview_id,
                "tasks.resume",
                Some(value.instructions.as_str()),
                None,
            ),
            Self::QueueResume(value) => (
                &value.project_id,
                &value.task_id,
                value.expected_revision,
                value.rules_revision,
                &value.preview_id,
                "queue.resume",
                None,
                None,
            ),
            Self::MessagesEnqueue(value) => (
                &value.project_id,
                &value.task_id,
                value.expected_revision,
                value.rules_revision,
                &value.preview_id,
                "messages.enqueue",
                Some(value.instructions.as_str()),
                None,
            ),
            Self::MessagesResume(value) => (
                &value.project_id,
                &value.task_id,
                value.expected_revision,
                value.rules_revision,
                &value.preview_id,
                "messages.resume",
                None,
                None,
            ),
            _ => return true,
        };
        if !enabled {
            return !id.starts_with("followup:");
        }
        let Some((request, result)) = saved else {
            return false;
        };
        request.project_id == *project
            && request.task_id == *task
            && request.expected_revision.0 == revision.0
            && request.rules_revision.0 == rules.0
            && result.plan.preview_id == *id
            && request.confirm_method == method
            && request.instructions.as_deref() == instructions
            && run.is_none_or(|run| request.run == run)
            && result.plan.wait_reason.is_none()
            && request.check(result).is_ok()
    }

    fn execute(self, connection: &mut Connection) -> Result<Response, hub_client::Error> {
        if let Self::Preview(value) = &self {
            connection.followup = None;
            let method = match value.action.as_deref() {
                Some("retry") => Some("tasks.retry"),
                Some("resume") => Some("tasks.resume"),
                Some(name @ ("queue.resume" | "messages.enqueue" | "messages.resume")) => {
                    Some(name)
                }
                _ => None,
            };
            if let Some(method) = method
                && connection
                    .welcome()
                    .capabilities
                    .iter()
                    .any(|name| name == "context.followup")
            {
                let client = &mut connection.client;
                let allowed = |card: &Card| {
                    card.task_id == value.task_id
                        && card.revision.0 == value.expected_revision.0
                        && !card.archived
                        && card.allowed_actions.iter().any(|action| action == method)
                };
                let detail = client.call(GetTask {
                    project_id: value.project_id.clone(),
                    task_id: value.task_id.clone(),
                })?;
                if detail.git_mode.as_deref() != Some("workspace")
                    || detail.prepared.is_some()
                    || detail.task.opinion_of.is_some()
                {
                    return Err(hub_client::Error::Protocol(Kind::Unsupported));
                }
                if !allowed(&detail.task)
                    || !client.view().is_some_and(|view| {
                        view.project_id == value.project_id && view.tasks.iter().any(allowed)
                    })
                    || value.index.is_some()
                {
                    return Err(hub_client::Error::Protocol(Kind::StaleRevision));
                }
                let run = detail
                    .attempts
                    .iter()
                    .map(|attempt| attempt.run.get())
                    .max()
                    .unwrap_or_default();
                if value.run.map(|attempt| attempt.get())
                    != (method == "tasks.retry").then_some(run)
                {
                    return Err(hub_client::Error::Protocol(Kind::StaleRun));
                }
                let rules = client.call(context::RulesQuery {
                    project_id: value.project_id.clone(),
                })?;
                let request = context::FollowupPreview {
                    project_id: value.project_id.clone(),
                    task_id: value.task_id.clone(),
                    expected_revision: value.expected_revision,
                    rules_revision: rules.rules_revision,
                    confirm_method: method.into(),
                    run,
                    instructions: value.instructions.clone(),
                };
                request.validate().map_err(hub_client::Error::Protocol)?;
                let result = client.call(request.clone())?;
                if !super::super::collaboration::project_checks_match(
                    &rules,
                    &result.execution.checks,
                ) || detail.backend.as_ref() != Some(&result.execution.agent)
                    || !matches_explicit_options(detail.options.as_ref(), &result.execution)
                {
                    return Err(hub_client::Error::Protocol(Kind::StaleResult));
                }
                let response = Response::Plan(
                    result.plan.clone(),
                    Some(Box::new((
                        result.execution.clone(),
                        result.snapshot_sha256.clone(),
                    ))),
                );
                connection.followup = Some(Box::new((request, result)));
                return Ok(response);
            }
        }
        if let Some((request, plan)) = connection.followup.as_deref() {
            macro_rules! confirm {
                ($value:expr,$method:ident) => {{
                    let confirmation = request
                        .$method(plan, $value.operation_id.clone())
                        .map_err(hub_client::Error::Protocol)?;
                    connection.followup = None;
                    return connection.client.call(confirmation).map(Response::Receipt);
                }};
            }
            match &self {
                Self::Retry(value) => confirm!(value, retry),
                Self::Resume(value) => confirm!(value, resume),
                Self::QueueResume(value) => confirm!(value, queue_resume),
                Self::MessagesEnqueue(value) => confirm!(value, message),
                Self::MessagesResume(value) => confirm!(value, messages_resume),
                _ => {}
            }
        }
        let client = &mut connection.client;
        match self {
            Self::Messages(project, task) => {
                return client.messages_all(project, task).map(Response::Messages);
            }
            Self::QueueEnqueue(value) => client.call(value),
            Self::QueueDequeue(value) => client.call(value),
            Self::QueueResume(value) => client.call(value),
            Self::MessagesEnqueue(value) => client.call(value),
            Self::MessagesEdit(value) => client.call(value),
            Self::MessagesRemove(value) => client.call(value),
            Self::MessagesMove(value) => client.call(value),
            Self::MessagesResume(value) => client.call(value),
            Self::Approve(value) => client.call(value),
            Self::Answer(value) => client.call(value),
            Self::Stop(value) => client.call(value),
            Self::Archive(value) => client.call(value),
            Self::Rules(value) => return client.call(value).map(Response::Rules),
            Self::ReviewQueue(value) => {
                return client.call(*value).map(Box::new).map(Response::Context);
            }
            Self::QueueSelection(value) => client.call(*value),
            Self::StartSelection(value) => client.call(*value),
            Self::ReviewSelection(value) => {
                return client.call(*value).map(Box::new).map(Response::Context);
            }
            Self::Context(value) => {
                return client.call(*value).map(Box::new).map(Response::Context);
            }
            Self::Get(value) => return client.call(value).map(Response::Details),
            Self::Copies(value) => return client.call(value).map(Response::Copies),
            Self::Preview(value) => {
                return client.call(value).map(|plan| Response::Plan(plan, None));
            }
            Self::CreateFromEditor(value) => {
                let lookup = OperationGet {
                    project_id: value.project_id.clone(),
                    operation_id: value.operation_id.clone(),
                };
                let receipt = client.call(value)?;
                // A concurrent client can create an identical card after our last snapshot.
                match client.call(lookup) {
                    Ok(found)
                        if receipt.task.task_id == found.task.task_id
                            && receipt.task.revision.0 == found.task.revision.0
                            && receipt.task.title == found.task.title =>
                    {
                        Ok(found)
                    }
                    Err(error @ hub_client::Error::Io(_)) => Err(error),
                    _ => Err(hub_client::Error::Protocol(Kind::OutcomeUnknown)),
                }
            }
            Self::Create(value) => client.call(value),
            Self::Edit(value) => client.call(value),
            Self::Start(value) => client.call(value),
            Self::Retry(value) => client.call(value),
            Self::Resume(value) => client.call(value),
            Self::LookupCreation(value) => {
                let first = client.call(value.clone())?;
                let second = client.call(value)?;
                if first.task.task_id != second.task.task_id
                    || first.task.revision.0 != second.task.revision.0
                    || first.task.title != second.task.title
                {
                    return Err(hub_client::Error::Protocol(Kind::OutcomeUnknown));
                }
                Ok(second)
            }
            Self::Lookup(value) => client.call(value),
        }
        .map(Response::Receipt)
    }
}

type Reply = Result<Response, Kind>;
struct Request {
    selected: Option<(String, Counter)>,
    previous: Option<Record>,
    snapshot: Option<Arc<Snapshot>>,
    command: Command,
    reply: async_channel::Sender<Reply>,
}

#[derive(Default)]
pub(super) struct Queue {
    pub(super) creation: Option<Arc<super::NativeCreation>>,
    pub(super) write: bool,
    pub(super) messages: bool,
    pub(super) interactions: bool,
    pending: Option<Request>,
    // The session pins both the profile and physical directory across a new grant.
    lost_start: Option<LostStart>,
}

struct LostStart {
    session: uuid::Uuid,
    root: String,
    task: String,
    start_revision: u64,
    enqueue_revision: Option<u64>,
    // A direct unknown outcome needs manual review, even after another grant.
    manual: bool,
    operation: OperationId,
}
impl Queue {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn seed_manual_review(
        &mut self,
        root: String,
        operation: OperationId,
        enqueue_revision: Option<u64>,
    ) {
        self.lost_start = Some(LostStart {
            session: uuid::Uuid::new_v4(),
            root,
            task: "task".into(),
            start_revision: 0,
            enqueue_revision,
            manual: true,
            operation,
        });
    }

    pub(super) fn forget_start(&mut self) {
        self.lost_start = None;
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }
}

impl Session {
    pub fn begin_start_lookup(&self, snapshot: &Snapshot) -> Option<(String, OperationId, bool)> {
        if !snapshot.writable
            || !snapshot.project.confirmed
            || !self.is_current(snapshot)
            || !self
                .endpoint
                .matches(std::path::Path::new(&snapshot.project.actual_root))
        {
            return None;
        }
        let mut shared = self.shared.lock().ok()?;
        // Hub assigns new project and repository IDs on restart.
        let lost = shared.tasks.lost_start.as_ref()?;
        if lost.session == snapshot.session_id
            || lost.root != snapshot.project.actual_root
            || shared.session_id != snapshot.session_id
        {
            return None;
        }
        let lost = shared.tasks.lost_start.as_mut()?;
        lost.session = snapshot.session_id;
        Some((lost.task.clone(), lost.operation.clone(), lost.manual))
    }

    pub fn enqueue_revision(&self, operation: &OperationId) -> Option<u64> {
        let shared = self.shared.lock().ok()?;
        let lost = shared.tasks.lost_start.as_ref()?;
        (lost.operation == *operation)
            .then_some(lost.enqueue_revision)
            .flatten()
    }

    pub fn can_check_start(
        &self,
        snapshot: &Snapshot,
        task: &str,
        operation: &OperationId,
    ) -> bool {
        snapshot.writable
            && snapshot.project.confirmed
            && self.is_current(snapshot)
            && self
                .endpoint
                .matches(std::path::Path::new(&snapshot.project.actual_root))
            && self.shared.lock().is_ok_and(|shared| {
                shared.session_id == snapshot.session_id
                    && shared.tasks.lost_start.as_ref().is_some_and(|lost| {
                        lost.root == snapshot.project.actual_root
                            && lost.session == snapshot.session_id
                            && lost.task == task
                            && lost.operation == *operation
                    })
            })
    }

    pub fn finish_start_lookup(&self, operation: &OperationId) {
        if let Ok(mut shared) = self.shared.lock()
            && shared
                .tasks
                .lost_start
                .as_ref()
                .is_some_and(|lost| lost.operation == *operation)
        {
            shared.tasks.forget_start();
        }
    }

    pub fn submit(
        &self,
        snapshot: Arc<Snapshot>,
        command: Command,
    ) -> impl Future<Output = Reply> + use<> {
        self.submit_selected(snapshot, command, None)
    }

    pub fn submit_selected(
        &self,
        snapshot: Arc<Snapshot>,
        command: Command,
        selected: Option<(String, Counter)>,
    ) -> impl Future<Output = Reply> + use<> {
        let disconnected = if matches!(
            command,
            Command::Rules(_)
                | Command::Context(_)
                | Command::ReviewSelection(_)
                | Command::ReviewQueue(_)
                | Command::Messages(..)
                | Command::Preview(_)
                | Command::Get(_)
                | Command::Copies(_)
        ) {
            Kind::Unavailable
        } else {
            Kind::OutcomeUnknown
        };
        let (reply, receiver) = async_channel::bounded(1);
        let valid = command.valid_for(&snapshot);
        let queued = if valid
            && snapshot.writable
            && self.is_current(&snapshot)
            && let Ok(mut shared) = self.shared.lock()
            && shared.tasks.pending.is_none()
            && !(matches!(
                command,
                Command::Start(_) | Command::StartSelection(_) | Command::QueueSelection(_)
            ) && shared.tasks.lost_start.is_some())
            && shared
                .state
                .snapshot
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &snapshot))
        {
            shared.tasks.pending = Some(Request {
                selected,
                previous: None,
                snapshot: Some(snapshot),
                command,
                reply,
            });
            true
        } else {
            false
        };
        async move {
            if !queued {
                return Err(Kind::StaleRevision);
            }
            receiver.recv().await.unwrap_or(Err(disconnected))
        }
    }
}

#[test]
fn card_creation_requires_the_same_rules_and_one_unchanged_executor() -> anyhow::Result<()> {
    let project_id: ProjectId = serde_json::from_str(r#""project""#)?;
    let agent: AgentInfo = serde_json::from_value(
        serde_json::json!({"backend":"qwen","cli":"/opt/qwen","state":"available"}),
    )?;
    let create = Create {
        project_id: project_id.clone(),
        operation_id: OperationId(uuid::Uuid::new_v4()),
        title: "Demo".into(),
        prompt: "Local task".into(),
    };
    let rules = context::Rules {
        project_id,
        rules_revision: Counter(4),
        text: String::new(),
        enabled: false,
        isolate_new_tasks: false,
        git: None,
        workflow: None,
    };
    let form = super::NativeCreation {
        rules: rules.clone(),
        agents: vec![agent.clone()],
    };
    let prepare = |rules: &context::Rules, agents: &[AgentInfo]| {
        form.prepare(&create, "qwen", Counter(4), rules, agents)
    };
    let request =
        prepare(&rules, &form.agents).ok_or_else(|| anyhow::anyhow!("valid creation rejected"))?;
    assert_eq!(request.operation_id, create.operation_id);
    assert!(request.git_mode.is_none() && request.options.model.is_none());
    assert!(prepare(&rules, &[]).is_none());
    assert!(prepare(&rules, &[agent.clone(), agent.clone()]).is_none());
    let mut changed = agent;
    changed.model = Some("different".into());
    assert!(prepare(&rules, &[changed]).is_none());
    for stale in [
        context::Rules {
            rules_revision: Counter(5),
            ..rules.clone()
        },
        context::Rules {
            isolate_new_tasks: true,
            ..rules.clone()
        },
        context::Rules {
            git: Some(serde_json::json!({})),
            ..rules
        },
    ] {
        assert!(prepare(&stale, &form.agents).is_none());
    }
    Ok(())
}

impl super::NativeCreation {
    fn prepare(
        &self,
        create: &Create,
        backend: &str,
        revision: Counter,
        current: &context::Rules,
        available: &[AgentInfo],
    ) -> Option<git::SelectedCreate> {
        if self.rules.rules_revision.0 != revision.0
            || current.rules_revision.0 != revision.0
            || self.rules.project_id != create.project_id
            || current.project_id != create.project_id
            || current.git.is_some()
            || current.isolate_new_tasks
            || serde_json::to_value(current).ok()? != serde_json::to_value(&self.rules).ok()?
        {
            return None;
        }
        let mut prior = self.agents.iter().filter(|agent| agent.backend == backend);
        let mut fresh = available.iter().filter(|agent| agent.backend == backend);
        let agent = prior.next()?;
        let verified = fresh.next()?;
        if prior.next().is_some()
            || fresh.next().is_some()
            || agent.cli != verified.cli
            || agent.mode != verified.mode
            || agent.model != verified.model
        {
            return None;
        }
        let request = git::SelectedCreate {
            agent: backend.to_owned(),
            options: TaskOptions {
                mode: None,
                model: None,
                effort: None,
            },
            project_id: create.project_id.clone(),
            operation_id: create.operation_id.clone(),
            title: create.title.clone(),
            prompt: create.prompt.clone(),
            git_mode: None,
            rules_revision: revision,
        };
        request.validate().ok()?;
        Some(request)
    }
}

impl Worker {
    pub(super) fn process_task(
        &self,
        connection: &mut Connection,
        project: &Resolved,
        grant_request: &str,
    ) -> Step<bool> {
        let Some(Request {
            selected,
            previous,
            snapshot,
            command,
            reply,
        }) = self.current()?.tasks.pending.take()
        else {
            return Ok(false);
        };
        if reply.is_closed() {
            return Ok(false);
        }
        let automatic = snapshot.is_none();
        if let Some(snapshot) = snapshot
            && !self
                .current()?
                .state
                .snapshot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
        {
            if reply.try_send(Err(Kind::StaleRevision)).is_err() {
                return Ok(false);
            }
            return Ok(true);
        }
        self.check()?;
        let mut command = command;
        if automatic && let Command::Lookup(query) | Command::LookupCreation(query) = &mut command {
            query.project_id = project.project_id.clone();
        }
        if let Command::Edit(edit) = &mut command
            && edit.options.is_some()
            && connection.configured_context()
        {
            if let Err(kind) =
                super::super::git_preview::verify_edit_options(connection, project, edit)
            {
                return Ok(reply.try_send(Err(kind)).is_ok());
            }
            self.check()?;
        }
        if (self.endpoint.is_working() || self.endpoint.is_remote())
            && !command.permitted_launch(connection.welcome())
        {
            return Ok(reply.try_send(Err(Kind::Unsupported)).is_ok());
        }
        if !command.accepts_followup(
            connection
                .welcome()
                .capabilities
                .iter()
                .any(|name| name == "context.followup"),
            connection.followup.as_deref(),
        ) {
            return Ok(reply.try_send(Err(Kind::StaleResult)).is_ok());
        }
        let selection_task = match &command {
            Command::Start(request) => {
                Some((request.task_id.clone(), request.expected_revision.0, None))
            }
            Command::StartSelection(request) => Some((
                request.start.task_id.clone(),
                request.start.expected_revision.0,
                None,
            )),
            Command::QueueSelection(request) => Some((
                request.enqueue.task_id.clone(),
                request.enqueue.expected_revision.0,
                Some(request.enqueue.expected_revision.0),
            )),
            _ => None,
        };

        let decision = matches!(command, Command::Answer(_) | Command::Approve(_));
        let operation = command.operation();
        let previewing_context = matches!(
            command,
            Command::Context(_) | Command::ReviewSelection(_) | Command::ReviewQueue(_)
        ) || matches!(&command, Command::Preview(request) if request.action.is_some() && connection.welcome().capabilities.iter().any(|name|name=="context.followup"));
        let context_request = previewing_context || matches!(command, Command::Rules(_));
        let enqueue = matches!(command, Command::QueueSelection(_));
        let task_change = matches!(
            command,
            Command::Edit(_) | Command::Create(_) | Command::CreateFromEditor(_)
        );
        let lookup = match &command {
            Command::Lookup(query) | Command::LookupCreation(query) => {
                Some(query.operation_id.clone())
            }
            _ => None,
        };
        let cards = super::super::connection::uses_card_creation(connection.welcome());
        let creation = if cards && let Command::Create(create) = &command {
            let Some((backend, revision)) = selected else {
                return Ok(reply.try_send(Err(Kind::Unsupported)).is_ok());
            };
            let Some(published) = self.current()?.tasks.creation.clone() else {
                return Ok(reply.try_send(Err(Kind::Unsupported)).is_ok());
            };
            let rules = connection
                .client
                .call(context::RulesQuery {
                    project_id: project.project_id.clone(),
                })
                .map_err(super::failure)?;
            let available = super::super::git_preview::selectable(
                super::super::git_preview::agent_list(connection, project)
                    .map_err(|_| Phase::Failed)?,
            );
            let Some(request) = published.prepare(create, &backend, revision, &rules, &available)
            else {
                return Ok(reply.try_send(Err(Kind::StaleRules)).is_ok());
            };
            Some(request)
        } else {
            None
        };
        let origin = command.record();
        let store = match &self.endpoint {
            super::Transport::Local(endpoint, _) if endpoint.is_working() => Some(Store::open(
                endpoint,
                &self.selection.canonical_root,
                connection.welcome(),
            )),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            super::Transport::Ssh { profile, .. } => profile.get().map(|announced| {
                let key = format!(
                    "{} {} {}",
                    self.selection.machine, self.selection.profile, announced
                );
                Store::scoped(
                    std::path::Path::new(&key),
                    &self.selection.canonical_root,
                    true,
                    connection.welcome(),
                )
            }),
            _ => None,
        };
        let store = store.transpose().map_err(|_| Phase::Failed)?;
        if let (Some(store), Some(record)) = (&store, &origin)
            && let Err(error) = store.begin(record)
        {
            let kind = if super::super::journal::busy(&error) {
                Kind::Busy
            } else {
                Kind::Unavailable
            };
            return Ok(reply.try_send(Err(kind)).is_ok());
        }
        let editor_create = matches!(command, Command::CreateFromEditor(_));
        let verify_creation = matches!(command, Command::LookupCreation(_));
        // SSH disconnect invalidates the worker generation even while the owner
        // is accepting the request. Record the lookup key before crossing IPC.
        if let Some((task, start_revision, enqueue_revision)) = selection_task.as_ref() {
            let mut shared = self.current()?;
            shared.tasks.lost_start = Some(LostStart {
                session: shared.session_id,
                root: project.actual_root.clone(),
                task: task.clone(),
                start_revision: *start_revision,
                enqueue_revision: *enqueue_revision,
                manual: false,
                operation: operation.clone().ok_or(Phase::Failed)?,
            });
        }
        if origin.is_some() {
            self.check()?;
            if cards {
                let grant = connection
                    .client
                    .call(AccessStatus {
                        request_id: grant_request.to_owned(),
                    })
                    .map_err(super::failure)?;
                let actions = self.current()?.tasks.actions();
                if grant.state != AccessState::Granted
                    || grant.project_id.as_ref() != Some(&project.project_id)
                    || !actions.iter().all(|right| grant.actions.contains(right))
                {
                    return Err(Phase::Revoked);
                }
            }
            self.check()?;
            drop(self.current()?);
            if self.forget.load(std::sync::atomic::Ordering::Acquire) || reply.is_closed() {
                return Ok(false);
            }
        }
        let response = if let Some(request) = creation {
            let client = &mut connection.client;
            client.call(request.clone()).and_then(|receipt| {
                let found = client
                    .recover_selected(&request)
                    .map_err(|_| hub_client::Error::Protocol(Kind::OutcomeUnknown))?;
                if !command.confirms(&found, &project.project_id)
                    || receipt.task.task_id != found.task.task_id
                    || !command.confirms(&receipt, &project.project_id)
                {
                    return Err(hub_client::Error::Protocol(Kind::OutcomeUnknown));
                }
                Ok(Response::Receipt(found))
            })
        } else {
            command.execute(connection)
        };
        let refused = response
            .as_ref()
            .is_err_and(super::super::journal::rejected);
        let untrusted_enqueue = enqueue
            && matches!(
                &response,
                Err(hub_client::Error::Protocol(Kind::WrongProject))
            );
        let mut result = match response {
            Ok(Response::Receipt(receipt))
                if selection_task
                    .as_ref()
                    .is_some_and(|(_, revision, _)| receipt.task.revision.0 <= *revision) =>
            {
                Err(Kind::OutcomeUnknown)
            }
            Ok(response) => Ok(response),
            Err(hub_client::Error::Remote(error)) => Err(error.data.kind),
            Err(hub_client::Error::Protocol(Kind::OutcomeUnknown)) => Err(Kind::OutcomeUnknown),
            Err(hub_client::Error::Protocol(Kind::WrongProject)) if verify_creation => {
                Err(Kind::OutcomeUnknown)
            }
            Err(hub_client::Error::Protocol(_)) if task_change => Err(Kind::OutcomeUnknown),
            Err(hub_client::Error::Protocol(Kind::WrongProject)) if context_request => {
                Err(Kind::WrongProject)
            }
            // The owner may have committed the write before the local receipt check failed.
            Err(hub_client::Error::Protocol(
                Kind::StaleRevision | Kind::StaleRun | Kind::OperationConflict,
            )) if enqueue => Err(Kind::OutcomeUnknown),
            Err(hub_client::Error::Protocol(Kind::StaleRevision)) => Err(Kind::StaleRevision),
            Err(hub_client::Error::Protocol(
                kind @ (Kind::StaleResult | Kind::StaleRules | Kind::LimitExceeded),
            )) if previewing_context => Err(kind),
            Err(hub_client::Error::Protocol(
                kind @ (Kind::WrongProject | Kind::AccessDenied | Kind::Expired),
            )) => Err(kind),
            Err(_) => {
                // The write may have committed. Only query its receipt after a new bind and subscription.
                if let Some(operation_id) = operation {
                    let mut shared = self.current()?;
                    let query = OperationGet {
                        project_id: project.project_id.clone(),
                        operation_id,
                    };
                    shared.tasks.pending = Some(Request {
                        selected: None,
                        previous: origin,
                        snapshot: None,
                        command: if editor_create {
                            Command::LookupCreation(query)
                        } else {
                            Command::Lookup(query)
                        },
                        reply,
                    });
                }
                return Err(Phase::Stale);
            }
        };
        if selection_task.is_some() {
            let mut shared = self.current()?;
            if let Some(lost) = &mut shared.tasks.lost_start
                && Some(&lost.operation) == operation.as_ref()
            {
                if untrusted_enqueue || matches!(result, Err(Kind::OutcomeUnknown)) {
                    lost.manual = true;
                } else {
                    shared.tasks.forget_start();
                }
            }
        }
        // The automatic lookup shares the write's reply channel. Its failure says
        // nothing about whether the original command was committed.
        if let Some(operation) = &lookup
            && matches!(
                result,
                Err(Kind::Busy | Kind::Unavailable | Kind::OutcomeUnknown)
            )
        {
            if automatic {
                result = Err(Kind::OutcomeUnknown);
            }
            let mut shared = self.current()?;
            if let Some(lost) = &mut shared.tasks.lost_start
                && lost.operation == *operation
                && lost.root == project.actual_root
            {
                lost.manual = true;
                result = Err(Kind::OutcomeUnknown);
            }
        }
        let saved = match (&store, &lookup) {
            (Some(store), Some(id)) => store.pending(id.0).map_err(|_| Phase::Failed)?,
            _ => None,
        };
        let checked = origin.as_ref().or(previous.as_ref()).or(saved.as_ref());
        if let (Some(record), Ok(Response::Receipt(receipt))) = (checked, &result)
            && (receipt.project_id != project.project_id || record.verify_task(receipt).is_err())
        {
            result = Err(Kind::OutcomeUnknown);
        }
        if let Ok(Response::Receipt(receipt)) = &result {
            let mut shared = self.current()?;
            if let Some(lost) = &shared.tasks.lost_start
                && lookup.as_ref() == Some(&lost.operation)
                && lost.root == project.actual_root
            {
                if lost.operation == receipt.operation_id
                    && receipt.task.revision.0 > lost.start_revision
                    && lost.enqueue_revision.is_none_or(|revision| {
                        receipt.active.is_none()
                            && revision.checked_add(1) == Some(receipt.task.revision.0)
                    })
                    && lost.task == receipt.task.task_id
                    && project.project_id == receipt.project_id
                {
                    shared.tasks.forget_start();
                } else {
                    if let Some(record) = &mut shared.tasks.lost_start {
                        record.manual = true;
                    }
                    // A mismatched lookup is not an operation_conflict from the owner.
                    result = Err(Kind::OutcomeUnknown);
                }
            }
        }
        if let (Some(store), Some(record)) = (&store, checked)
            && (matches!(result, Ok(Response::Receipt(_))) || origin.is_some() && refused)
            && store.finish(record.id).is_err()
        {
            result = Err(Kind::OutcomeUnknown);
        }
        let project_mismatch = context_request && matches!(result, Err(Kind::WrongProject));
        let denied = !(decision && matches!(result, Err(Kind::Expired)))
            && matches!(
                result,
                Err(Kind::WrongProject | Kind::AccessDenied | Kind::Expired)
            );
        let refresh = connection.client.view().is_none()
            || (decision && matches!(result, Err(Kind::Expired | Kind::AlreadyResolved)))
            || matches!(
                result,
                Err(Kind::Busy
                    | Kind::StaleResult
                    | Kind::StaleRevision
                    | Kind::StaleRules
                    | Kind::StaleRun)
            );
        self.check()?;
        if let Err(async_channel::TrySendError::Full(_)) = reply.try_send(result) {
            return Err(Phase::Failed);
        }
        if project_mismatch {
            return Err(Phase::ProjectMismatch);
        }
        if denied {
            return Err(Phase::Revoked);
        }
        if refresh {
            return Err(Phase::Stale);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn same_uuid_cannot_confirm_another_task_or_run() -> anyhow::Result<()> {
        use anyhow::Context;
        let mut receipt: Receipt = serde_json::from_value(
            json!({"project_id":"A","task":{"task_id":"1","revision":"7","title":"Test","status":"planned","archived":false,"allowed_actions":[]},"active":{"task_id":"1","run_token":"other","run":1,"role":"executor"},"operation_id":uuid::Uuid::new_v4()}),
        )?;
        let command = Command::Approve(Approve {
            project_id: receipt.project_id.clone(),
            operation_id: receipt.operation_id.clone(),
            task_id: "1".into(),
            expected_revision: Counter(7),
            request_id: "question".into(),
            run_token: RunToken("original".into()),
            allow: true,
        });
        assert!(!command.confirms(&receipt, &receipt.project_id));
        receipt
            .active
            .as_mut()
            .context("missing active run")?
            .run_token = RunToken("original".into());
        assert!(command.confirms(&receipt, &receipt.project_id));
        let original = receipt.project_id.clone();
        receipt.project_id = ProjectId("rebound".into());
        assert!(!command.confirms(&receipt, &original));
        assert!(command.confirms(&receipt, &receipt.project_id));
        receipt.active = None;
        let command = Command::QueueDequeue(QueueDequeue {
            project_id: receipt.project_id.clone(),
            operation_id: receipt.operation_id.clone(),
            task_id: "2".into(),
            expected_revision: Counter(6),
        });
        assert!(!command.confirms(&receipt, &receipt.project_id));
        Ok(())
    }

    #[test]
    fn archive_receipt_must_confirm_task_and_direction() -> anyhow::Result<()> {
        let mut receipt: Receipt = serde_json::from_value(
            json!({"project_id":"A","task":{"task_id":"1","revision":"7","title":"Test","status":"planned","archived":false,"allowed_actions":[]},"active":null,"operation_id":uuid::Uuid::new_v4()}),
        )?;
        let command = Command::Archive(Archive {
            project_id: receipt.project_id.clone(),
            operation_id: receipt.operation_id.clone(),
            task_id: "1".into(),
            expected_revision: Counter(6),
            archived: true,
        });
        assert!(!command.confirms(&receipt, &receipt.project_id));
        receipt.task.archived = true;
        assert!(command.confirms(&receipt, &receipt.project_id));
        receipt.task.task_id = "2".into();
        assert!(!command.confirms(&receipt, &receipt.project_id));
        Ok(())
    }

    #[test]
    fn context_needs_a_confirmed_writable_unstarted_draft() -> anyhow::Result<()> {
        let mut snapshot = Snapshot {
            restricted_execution: false,
            native_execution: Default::default(),
            configured_git: false,
            creation: None,
            configured_context: false,
            missing_policy: false,
            session_id: uuid::Uuid::new_v4(),
            writable: true,
            context: true,
            confirm_context: false,
            enqueue_context: false,
            messages: false,
            interactions: false,
            generation: 1,
            project: serde_json::from_value(
                json!({"project_id":"p1","canonical_root":"/a","actual_root":"/a","repository_id":"r1","confirmed":true}),
            )?,
            view: serde_json::from_value(json!({
                "project_id":"p1","cursor":{"epoch":"first","seq":"1"},
                "tasks":[{"task_id":"6","revision":"2","title":"Test","status":"planned","archived":false,"allowed_actions":["tasks.preview"]}],
                "active":[],"queue":[],"pending":[],"results":[]
            }))?,
        };
        let edit = Command::Edit(Edit {
            project_id: snapshot.view.project_id.clone(),
            operation_id: OperationId(uuid::Uuid::new_v4()),
            task_id: "6".into(),
            expected_revision: Counter(2),
            prompt: Some("updated".into()),
            options: None,
        });
        assert!(!edit.valid_for(&snapshot));
        let card = snapshot
            .view
            .tasks
            .first_mut()
            .ok_or_else(|| anyhow::anyhow!("card missing"))?;
        card.allowed_actions.push("tasks.edit".into());
        assert!(edit.valid_for(&snapshot));
        snapshot
            .view
            .tasks
            .first_mut()
            .ok_or_else(|| anyhow::anyhow!("card missing"))?
            .allowed_actions
            .retain(|name| name != "tasks.edit");
        let lookup = Command::Lookup(OperationGet {
            project_id: ProjectId("old".into()),
            operation_id: OperationId(uuid::Uuid::new_v4()),
        });
        assert!(!lookup.valid_for(&snapshot));
        let request: serde_json::Value = serde_json::from_str(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../ferron/tests/fixtures/agent-hub/v1/context.jsonl"
            ))
            .lines()
            .nth(2)
            .ok_or_else(|| anyhow::anyhow!("missing preview"))?,
        )?;
        let command = Command::Context(serde_json::from_value(request["params"].clone())?);
        assert!(command.valid_for(&snapshot));
        assert!(command.operation().is_none());
        snapshot.context = false;
        assert!(!command.valid_for(&snapshot));
        snapshot.context = true;
        snapshot.writable = false;
        assert!(!command.valid_for(&snapshot));
        snapshot.writable = true;
        snapshot.project.confirmed = false;
        assert!(!command.valid_for(&snapshot));
        snapshot.project.confirmed = true;
        snapshot.project.repository_id = "other".into();
        assert!(!command.valid_for(&snapshot));
        snapshot.project.repository_id = "r1".into();
        snapshot.view.active = serde_json::from_value(
            json!([{"task_id":"6","run_token":"live","run":null,"role":"agent"}]),
        )?;
        assert!(!command.valid_for(&snapshot));
        Ok(())
    }

    #[test]
    fn preflight_stop_and_messages_are_bound_to_live_grant() -> anyhow::Result<()> {
        let project_id = ProjectId("A".into());
        let mut snapshot = Snapshot {
            restricted_execution: false,
            native_execution: Default::default(),
            configured_git: false,
            creation: None,
            configured_context: false,
            missing_policy: false,
            session_id: uuid::Uuid::new_v4(),
            writable: true,
            context: false,
            confirm_context: false,
            enqueue_context: false,
            messages: false,
            interactions: false,
            generation: 1,
            project: serde_json::from_value(
                json!({"project_id":"A","canonical_root":"/a","actual_root":"/a","repository_id":"repo","confirmed":true}),
            )?,
            view: serde_json::from_value(json!({
                "project_id":"A","cursor":{"epoch":"first","seq":"1"},
                "tasks":[{"task_id":"1","revision":"7","title":"Test","status":"planned","archived":false,"allowed_actions":["tasks.stop","messages.list"]}],
                "active":[{"task_id":"1","run_token":"first","run":null,"role":"agent"}],
                "queue":[],"pending":[],"results":[]
            }))?,
        };
        let stop = |token: &str, revision| {
            Command::Stop(Stop {
                project_id: project_id.clone(),
                task_id: "1".into(),
                operation_id: OperationId(uuid::Uuid::new_v4()),
                expected_revision: Counter(revision),
                run_token: RunToken(token.into()),
            })
        };
        assert!(stop("first", 7).valid_for(&snapshot));
        assert!(!stop("first", 6).valid_for(&snapshot));
        assert!(!stop("other", 7).valid_for(&snapshot));
        let decision = Command::Approve(Approve {
            project_id: project_id.clone(),
            task_id: "1".into(),
            operation_id: OperationId(uuid::Uuid::new_v4()),
            expected_revision: Counter(7),
            run_token: RunToken("first".into()),
            request_id: "one".into(),
            allow: true,
        });
        let mut pending: Pending = serde_json::from_value(
            json!({"task_id":"1","run_token":"first","request_id":"one","kind":"approval","text":"Approve","revision":"7","deadline":"2099-01-01T00:00:00Z"}),
        )?;
        snapshot.view.pending = vec![pending.clone()];
        assert!(!decision.valid_for(&snapshot));
        snapshot.interactions = true;
        assert!(decision.valid_for(&snapshot));
        pending.request_id = "two".into();
        snapshot.view.pending = vec![pending.clone()];
        assert!(!decision.valid_for(&snapshot));
        pending.request_id = "one".into();
        pending.deadline = "2000-01-01T00:00:00Z".into();
        snapshot.view.pending = vec![pending];
        assert!(!decision.valid_for(&snapshot));
        snapshot.view.active.clear();
        assert!(!stop("first", 7).valid_for(&snapshot));
        let list = Command::Messages(project_id, "1".into());
        assert!(!list.valid_for(&snapshot));
        snapshot.messages = true;
        assert!(list.valid_for(&snapshot));
        snapshot.view.tasks.clear();
        assert!(!list.valid_for(&snapshot));
        Ok(())
    }
}

#[test]
fn followup_requires_same_attempt_action_and_snapshot() -> anyhow::Result<()> {
    let request = context::FollowupPreview {
        project_id: ProjectId("p".into()),
        task_id: "1".into(),
        expected_revision: Counter(4),
        rules_revision: Counter(7),
        confirm_method: "tasks.retry".into(),
        run: 2,
        instructions: None,
    };
    let mut result: context::FollowupPlan = serde_json::from_value(
        serde_json::json!({"project_id":"p","task_id":"1","revision":"4","rules_revision":"7","last_run":2,"agent":"fixture","prompt":"Check","base":"workspace","policy":"configured","preview_id":"followup:test","allowed_actions":["tasks.retry"],"snapshot_sha256":"","execution":{"agent":"fixture","cli":"fixture","policy":"configured","approval":"manual","network":false,"checks":[],"workspace":"workspace","source_writable":true}}),
    )?;
    result.snapshot_sha256 = request
        .snapshot(&result)
        .map_err(|_| anyhow::anyhow!("snapshot"))?;
    let saved = (request, result);
    let command = Command::Retry(Retry {
        project_id: ProjectId("p".into()),
        task_id: "1".into(),
        operation_id: OperationId(uuid::Uuid::new_v4()),
        expected_revision: Counter(4),
        rules_revision: Counter(7),
        preview_id: "followup:test".into(),
        run: std::num::NonZeroU32::new(2).ok_or_else(|| anyhow::anyhow!("run"))?,
        instructions: None,
    });
    let hello = super::super::git_preview::working_hello();
    assert!(command.permitted_launch(&hello));
    for missing in ["context.effective", "context.followup"] {
        let mut old = hello.clone();
        old.capabilities.retain(|cap| cap != missing);
        assert!(!command.permitted_launch(&old));
    }
    assert!(command.accepts_followup(true, Some(&saved)));
    assert!(!command.accepts_followup(true, None));
    assert!(!command.accepts_followup(false, Some(&saved)));
    let mut changed = saved.clone();
    changed.0.run = 1;
    assert!(!command.accepts_followup(true, Some(&changed)));
    let mut changed = saved.clone();
    changed.0.confirm_method = "tasks.resume".into();
    assert!(!command.accepts_followup(true, Some(&changed)));
    let mut changed = saved;
    changed.1.plan.prompt.push('!');
    assert!(!command.accepts_followup(true, Some(&changed)));
    Ok(())
}
