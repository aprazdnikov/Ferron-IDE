use crate::Failure;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::num::NonZeroU32;

pub const MAX_FRAME: usize = 1_048_576;
pub const VERSION: &str = "1.0";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    IncompatibleVersion,
    Unsupported,
    AccessDenied,
    WrongProject,
    StaleRevision,
    StaleRules,
    StaleRun,
    AlreadyResolved,
    Expired,
    OperationConflict,
    OutcomeUnknown,
    LimitExceeded,
    Busy,
    Unavailable,
    StaleResult,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reset {
    None,
    Snapshot,
    Access,
}

impl ErrorKind {
    pub(crate) fn reset(self) -> Reset {
        match self {
            Self::WrongProject | Self::AccessDenied | Self::Expired => Reset::Access,
            Self::StaleRevision
            | Self::StaleRules
            | Self::StaleRun
            | Self::StaleResult
            | Self::OutcomeUnknown => Reset::Snapshot,
            _ => Reset::None,
        }
    }
}

pub fn frame(bytes: &[u8]) -> Result<Value, Failure> {
    if bytes.len() > MAX_FRAME + 1 {
        return Err(Failure::TooLarge);
    }
    let body = bytes.strip_suffix(b"\n").ok_or(Failure::IncompleteFrame)?;
    if body.contains(&b'\n') {
        return Err(Failure::InvalidFrame);
    }
    let message: Value = serde_json::from_slice(body).map_err(|_| Failure::InvalidFrame)?;
    if message["jsonrpc"] != "2.0" {
        return Err(Failure::InvalidFrame);
    }
    Ok(message)
}

pub fn response(message: &Value, id: &str) -> Result<Value, Failure> {
    if message["jsonrpc"] != "2.0" || message["id"] != id || message.get("method").is_some() {
        return Err(Failure::InvalidFrame);
    }
    match (message.get("result"), message.get("error")) {
        (Some(result), None) => Ok(result.clone()),
        (None, Some(error)) => {
            if i32::deserialize(&error["code"]).is_err() || !error["message"].is_string() {
                return Err(Failure::InvalidFrame);
            }
            let kind = ErrorKind::deserialize(&error["data"]["kind"])
                .map_err(|_| Failure::InvalidFrame)?;
            Err(Failure::Protocol(kind))
        }
        _ => Err(Failure::InvalidFrame),
    }
}

pub(crate) fn supports(method: &str, advertised: &[String]) -> bool {
    use hub_protocol::{AccessRequest, AccessStatus, Bind, Health, Hello, Method, Revoke};
    match method {
        Hello::NAME
        | Health::NAME
        | AccessRequest::NAME
        | AccessStatus::NAME
        | Bind::NAME
        | Revoke::NAME => true,
        "operations.get" if advertised.iter().any(|name| name == "interactions") => true,
        _ => capability(method)
            .is_some_and(|required| advertised.iter().any(|name| name == required)),
    }
}

fn capability(method: &str) -> Option<&'static str> {
    match method {
        "projects.rules" => Some("context"),
        "events.subscribe" | "projects.resolve" | "agents.list" | "projects.list"
        | "tasks.list" | "tasks.get" | "queue.list" | "worktrees.list" => Some("tasks.read"),
        "tasks.create" | "tasks.preview" | "tasks.start" | "tasks.retry" | "tasks.resume"
        | "tasks.edit" | "tasks.stop" | "tasks.archive" | "operations.get" | "queue.enqueue"
        | "queue.dequeue" | "queue.resume" => Some("tasks.write"),
        "messages.list" | "messages.enqueue" | "messages.edit" | "messages.move"
        | "messages.remove" | "messages.resume" => Some("messages"),
        "approvals.list" | "questions.respond" | "approvals.respond" => Some("interactions"),
        "results.get" | "tasks.rework" => Some("review"),
        _ => None,
    }
}

#[derive(Deserialize)]
pub struct Limits {
    pub frame_bytes: u32,
    pub prompt_bytes: u32,
    pub title_bytes: u32,
}

#[derive(Deserialize)]
pub struct Welcome {
    pub version: String,
    pub app_version: String,
    pub limits: Limits,
    capabilities: Vec<String>,
}

#[derive(Deserialize)]
struct Grant {
    project_id: String,
    actions: Vec<String>,
    binding_id: String,
}

#[derive(Deserialize)]
struct Cursor {
    epoch: String,
    seq: String,
}

#[derive(Deserialize)]
pub struct Task {
    pub task_id: String,
    pub status: String,
    pub revision: String,
    pub archived: bool,
    allowed_actions: Vec<String>,
}

#[derive(Deserialize)]
pub struct Active {
    pub task_id: String,
    pub run_token: String,
    pub run: Option<NonZeroU32>,
}

#[derive(Deserialize)]
pub struct Attempt {
    pub task_id: String,
    pub step: NonZeroU32,
    pub run: NonZeroU32,
    pub state: String,
    pub rework_of: Option<NonZeroU32>,
    pub retry_of: Option<NonZeroU32>,
}

#[derive(Deserialize)]
pub struct Queued {
    pub task_id: String,
    pub state: String,
    pub reason: String,
}

#[derive(Deserialize)]
struct Pending {
    task_id: String,
    request_id: String,
    run_token: String,
    kind: String,
    deadline: DateTime<Utc>,
}

#[derive(Deserialize)]
pub struct Snapshot {
    project_id: String,
    cursor: Cursor,
    pub tasks: Vec<Task>,
    pub active: Vec<Active>,
    pub results: Vec<Attempt>,
    pub queue: Vec<Queued>,
    pending: Vec<Pending>,
}

#[derive(Deserialize)]
pub struct Plan {
    pub project_id: String,
    pub task_id: String,
    pub preview_id: String,
    pub rules_revision: String,
    pub prompt: String,
    pub agent: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub policy: String,
    pub base: String,
}

#[derive(Deserialize)]
pub struct Saved {
    pub sha: String,
    pub path: String,
    pub time: String,
    pub mode: String,
    pub project_id: String,
    pub attempt: Attempt,
    pub diff: String,
    pub truncated: bool,
}

impl Saved {
    pub fn complete_diff(&self) -> Option<&str> {
        (!self.truncated).then_some(&self.diff)
    }
}

struct PendingAccess {
    root: String,
    request: String,
    deadline: DateTime<Utc>,
    actions: Vec<String>,
}

pub struct Client {
    welcome: Welcome,
    pending_access: Option<PendingAccess>,
    grant: Option<Grant>,
    root: Option<String>,
    resolved: bool,
    snapshot: Option<Snapshot>,
}

impl Client {
    pub fn hello(result: &Value) -> Result<Self, Failure> {
        let welcome = Welcome::deserialize(result).map_err(|_| Failure::InvalidFrame)?;
        if welcome.version != VERSION {
            return Err(Failure::Incompatible);
        }
        Ok(Self {
            welcome,
            pending_access: None,
            grant: None,
            root: None,
            resolved: false,
            snapshot: None,
        })
    }

    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    pub fn supports(&self, method: &str) -> bool {
        supports(method, &self.welcome.capabilities)
    }

    fn permits(&self, method: &str, project: &str) -> bool {
        self.supports(method)
            && self.grant.as_ref().is_some_and(|grant| {
                grant.project_id == project
                    && grant
                        .actions
                        .iter()
                        .any(|action| Some(action.as_str()) == capability(method))
            })
    }

    pub fn revoke(&mut self) {
        self.pending_access = None;
        self.grant = None;
        self.root = None;
        self.resolved = false;
        self.snapshot = None;
    }

    pub fn access(
        &mut self,
        root: &str,
        method: &str,
        params: &Value,
        result: &Value,
        now: DateTime<Utc>,
    ) -> Result<(), Failure> {
        let pending = self.pending_access.take();
        self.revoke();
        let request = result["request_id"].as_str().ok_or(Failure::InvalidFrame)?;
        if root.trim().is_empty() || request.is_empty() {
            return Err(Failure::Denied);
        }
        let (actions, original_deadline) = match method {
            "access.status" => {
                let pending = pending.ok_or(Failure::Denied)?;
                if pending.root != root
                    || pending.request != request
                    || params["request_id"] != request
                    || now >= pending.deadline
                {
                    return Err(Failure::Denied);
                }
                (pending.actions, Some(pending.deadline))
            }
            "access.request" if params["root"] == root => (
                Vec::<String>::deserialize(&params["actions"])
                    .map_err(|_| Failure::InvalidFrame)?,
                None,
            ),
            "access.bind"
                if params["root"] == root && params["binding_id"] == result["binding_id"] =>
            {
                (Vec::new(), None)
            }
            _ => return Err(Failure::Denied),
        };
        match result["state"].as_str() {
            Some("pending") if method == "access.request" || method == "access.status" => {
                let deadline = DateTime::<Utc>::deserialize(&result["deadline"])
                    .map_err(|_| Failure::InvalidFrame)?;
                let deadline =
                    original_deadline.map_or(deadline, |original| original.min(deadline));
                if deadline <= now {
                    return Err(Failure::Denied);
                }
                self.pending_access = Some(PendingAccess {
                    root: root.to_owned(),
                    request: request.to_owned(),
                    deadline,
                    actions,
                });
                Err(Failure::NotReady)
            }
            Some("granted") => {
                let grant = Grant::deserialize(result).map_err(|_| Failure::InvalidFrame)?;
                if grant.binding_id.is_empty()
                    || grant.project_id.is_empty()
                    || (method != "access.bind"
                        && grant.actions.iter().any(|action| !actions.contains(action)))
                {
                    return Err(Failure::Denied);
                }
                self.grant = Some(grant);
                self.root = Some(root.to_owned());
                Ok(())
            }
            _ => Err(Failure::Denied),
        }
    }

    pub fn resolve(&mut self, result: &Value) -> Result<(), Failure> {
        self.resolved = false;
        self.snapshot = None;
        let project = result["project_id"].as_str().ok_or(Failure::InvalidFrame)?;
        let root = self.root.as_deref().ok_or(Failure::Denied)?;
        if !self.permits("projects.resolve", project)
            || result["confirmed"] != true
            || result["canonical_root"] != root
            || result["actual_root"] != root
            || result["repository_id"].as_str().is_none_or(str::is_empty)
        {
            return Err(Failure::Denied);
        }
        self.resolved = true;
        Ok(())
    }

    pub fn subscribe(&mut self, result: &Value) -> Result<(), Failure> {
        self.snapshot = None;
        let project = result["project_id"].as_str().ok_or(Failure::InvalidFrame)?;
        if self
            .grant
            .as_ref()
            .is_some_and(|grant| grant.project_id != project)
        {
            self.revoke();
            return Err(Failure::Protocol(ErrorKind::WrongProject));
        }
        if !self.resolved || !self.permits("events.subscribe", project) {
            return Err(Failure::Denied);
        }
        let snapshot = Snapshot::deserialize(result).map_err(|_| Failure::InvalidFrame)?;
        counter(&snapshot.cursor.seq)?;
        self.snapshot = Some(snapshot);
        Ok(())
    }

    pub fn changed(&mut self, message: &Value) -> Result<bool, Failure> {
        let result = self.apply_event(message);
        if let Err(error) = result {
            self.invalidate(error);
        }
        result
    }

    pub fn project_reply(
        &mut self,
        request: &Value,
        response: Result<Value, Failure>,
    ) -> Result<Value, Failure> {
        let result = response.inspect_err(|error| self.invalidate(*error))?;
        let view = self.snapshot.as_ref().ok_or(Failure::NotReady)?;
        let params = &request["params"];
        if params["project_id"] != view.project_id || result["project_id"] != view.project_id {
            self.revoke();
            return Err(Failure::Protocol(ErrorKind::WrongProject));
        }
        let method = request["method"].as_str().ok_or(Failure::InvalidFrame)?;
        if !self.permits(method, &view.project_id) {
            return Err(Failure::Denied);
        }
        verify_result(method, params, &result).inspect_err(|_| self.snapshot = None)?;
        Ok(result)
    }

    fn invalidate(&mut self, failure: Failure) {
        match failure {
            Failure::Protocol(kind) => match kind.reset() {
                Reset::Access => self.revoke(),
                Reset::Snapshot => self.snapshot = None,
                Reset::None => {}
            },
            _ => self.snapshot = None,
        }
    }

    fn apply_event(&mut self, message: &Value) -> Result<bool, Failure> {
        if message["method"] != "events.changed" || message.get("id").is_some() {
            return Err(Failure::InvalidFrame);
        }
        let current = self.snapshot.as_ref().ok_or(Failure::NotReady)?;
        let next = &message["params"];
        if next["project_id"] != current.project_id {
            return Err(Failure::Protocol(ErrorKind::WrongProject));
        }
        let previous = counter(&current.cursor.seq)?;
        let sequence = next["cursor"]["seq"]
            .as_str()
            .and_then(|value| counter(value).ok());
        if next["cursor"]["epoch"] == current.cursor.epoch
            && sequence.is_some_and(|number| number <= previous)
        {
            return Ok(false);
        }
        if next["cursor"]["epoch"] != current.cursor.epoch
            || sequence.is_none()
            || previous.checked_add(1) != sequence
        {
            return Err(Failure::Disconnected);
        }
        self.subscribe(next)?;
        Ok(true)
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    pub fn check_request(
        &self,
        method: &str,
        params: &Value,
        now: DateTime<Utc>,
    ) -> Result<(), Failure> {
        if method == "access.revoke" {
            let grant = self.grant.as_ref().ok_or(Failure::Denied)?;
            let revoke =
                hub_protocol::Revoke::deserialize(params).map_err(|_| Failure::InvalidFrame)?;
            if revoke.project_id.0 != grant.project_id {
                return Err(Failure::Protocol(ErrorKind::WrongProject));
            }
            return if revoke.binding_id == grant.binding_id {
                Ok(())
            } else {
                Err(Failure::Denied)
            };
        }
        let view = self.snapshot.as_ref().ok_or(Failure::NotReady)?;
        if params["project_id"] != view.project_id {
            return Err(Failure::Protocol(ErrorKind::WrongProject));
        }
        if !self.supports(method) {
            return Err(Failure::Protocol(ErrorKind::Unsupported));
        }
        if !self.permits(method, &view.project_id) {
            return Err(Failure::Denied);
        }
        let allowed = match method {
            "approvals.list" | "questions.respond" | "approvals.respond" => {
                self.can_respond(method, params, now)
            }
            "tasks.create" => true,
            "results.get" => view.results.iter().any(|attempt| {
                params["task_id"] == attempt.task_id && params["run"] == attempt.run.get()
            }),
            "tasks.start" | "tasks.preview" | "tasks.rework" => view.tasks.iter().any(|task| {
                params["task_id"] == task.task_id
                    && params["expected_revision"] == task.revision
                    && self.can_act(&task.task_id, method)
            }),
            _ => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(Failure::NotReady)
        }
    }

    pub fn can_act(&self, task_id: &str, method: &str) -> bool {
        if method.starts_with("queue.") || method.starts_with("messages.") {
            return false;
        }
        self.snapshot.as_ref().is_some_and(|view| {
            self.permits(method, &view.project_id)
                && view.tasks.iter().any(|task| {
                    task.task_id == task_id
                        && !task.archived
                        && (method != "tasks.start" || task.status == "planned")
                        && matches!(
                            task.status.as_str(),
                            "planned" | "needs_review" | "accepted" | "deferred"
                        )
                        && task.allowed_actions.iter().any(|action| action == method)
                })
        })
    }

    pub fn can_respond(&self, method: &str, params: &Value, now: DateTime<Utc>) -> bool {
        let Some(view) = self.snapshot.as_ref() else {
            return false;
        };
        let kind = match method {
            "questions.respond" => "question",
            "approvals.respond" => "approval",
            _ => return false,
        };
        params["project_id"] == view.project_id
            && self.permits(method, &view.project_id)
            && view.tasks.iter().any(|task| {
                params["task_id"] == task.task_id
                    && params["expected_revision"] == task.revision
                    && matches!(task.status.as_str(), "planned" | "needs_review")
                    && !task.archived
            })
            && view.active.iter().any(|active| {
                params["task_id"] == active.task_id && params["run_token"] == active.run_token
            })
            && view.pending.iter().any(|item| {
                item.kind == kind
                    && item.deadline > now
                    && params["task_id"] == item.task_id
                    && params["run_token"] == item.run_token
                    && params["request_id"] == item.request_id
            })
    }
}

fn counter(value: &str) -> Result<u64, Failure> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Failure::InvalidFrame);
    }
    value.parse().map_err(|_| Failure::InvalidFrame)
}

fn verify_result(method: &str, params: &Value, result: &Value) -> Result<(), Failure> {
    match method {
        "results.get" => {
            let attempt = Saved::deserialize(result)
                .map_err(|_| Failure::InvalidFrame)?
                .attempt;
            if params["task_id"] != attempt.task_id || params["run"] != attempt.run.get() {
                return Err(Failure::Protocol(ErrorKind::StaleResult));
            }
        }
        "tasks.preview" => {
            let plan = Plan::deserialize(result).map_err(|_| Failure::InvalidFrame)?;
            counter(&plan.rules_revision)?;
            if params["task_id"] != plan.task_id {
                return Err(Failure::Protocol(ErrorKind::StaleRevision));
            }
        }
        "tasks.create" | "tasks.start" | "tasks.rework" | "approvals.respond"
        | "questions.respond" => {
            if !params["operation_id"].is_string()
                || params["operation_id"] != result["operation_id"]
            {
                return Err(Failure::Protocol(ErrorKind::OperationConflict));
            }
            let task = Task::deserialize(&result["task"]).map_err(|_| Failure::InvalidFrame)?;
            if method != "tasks.create" && params["task_id"] != task.task_id {
                return Err(Failure::Protocol(ErrorKind::StaleRevision));
            }
            if !result["active"].is_null() {
                let active =
                    Active::deserialize(&result["active"]).map_err(|_| Failure::InvalidFrame)?;
                if active.task_id != task.task_id
                    || (matches!(method, "approvals.respond" | "questions.respond")
                        && params["run_token"] != active.run_token)
                {
                    return Err(Failure::Protocol(ErrorKind::StaleRun));
                }
            }
        }
        _ => return Err(Failure::Protocol(ErrorKind::Unsupported)),
    }
    Ok(())
}
