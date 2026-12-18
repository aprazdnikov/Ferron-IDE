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
    if message["id"] != id || message.get("method").is_some() {
        return Err(Failure::InvalidFrame);
    }
    match (message.get("result"), message.get("error")) {
        (Some(result), None) => Ok(result.clone()),
        (None, Some(error)) => {
            let kind = ErrorKind::deserialize(&error["data"]["kind"])
                .map_err(|_| Failure::InvalidFrame)?;
            Err(Failure::Protocol(kind))
        }
        _ => Err(Failure::InvalidFrame),
    }
}

fn capability(method: &str) -> Option<&'static str> {
    match method {
        "events.subscribe" | "projects.resolve" => Some("tasks.read"),
        "tasks.create" | "tasks.preview" | "tasks.start" => Some("tasks.write"),
        "questions.respond" | "approvals.respond" => Some("interactions"),
        "results.get" | "tasks.rework" => Some("review"),
        _ => None,
    }
}

#[derive(Deserialize)]
struct Welcome {
    version: String,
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
pub struct Saved {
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

#[derive(Default)]
pub struct Client {
    capabilities: Vec<String>,
    pending_access: Option<(String, String, DateTime<Utc>)>,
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
            capabilities: welcome.capabilities,
            ..Self::default()
        })
    }

    pub fn supports(&self, method: &str) -> bool {
        capability(method)
            .is_some_and(|required| self.capabilities.iter().any(|name| name == required))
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
        result: &Value,
        now: DateTime<Utc>,
    ) -> Result<(), Failure> {
        let pending = self.pending_access.take();
        self.revoke();
        let request = result["request_id"].as_str().ok_or(Failure::InvalidFrame)?;
        match method {
            "access.status"
                if pending.as_ref().is_some_and(|(path, id, deadline)| {
                    path == root && id == request && now < *deadline
                }) => {}
            "access.request" | "access.bind" => {}
            _ => return Err(Failure::Denied),
        }
        match result["state"].as_str() {
            Some("pending") if method == "access.request" || method == "access.status" => {
                let deadline = DateTime::<Utc>::deserialize(&result["deadline"])
                    .map_err(|_| Failure::InvalidFrame)?;
                let deadline = pending.map_or(deadline, |(_, _, original)| original.min(deadline));
                if deadline <= now {
                    return Err(Failure::Denied);
                }
                self.pending_access = Some((root.to_owned(), request.to_owned(), deadline));
                Err(Failure::NotReady)
            }
            Some("granted") => {
                let grant = Grant::deserialize(result).map_err(|_| Failure::InvalidFrame)?;
                if grant.binding_id.is_empty() || grant.project_id.is_empty() {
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
        if !self.resolved || !self.permits("events.subscribe", project) {
            return Err(Failure::Denied);
        }
        let snapshot = Snapshot::deserialize(result).map_err(|_| Failure::InvalidFrame)?;
        counter(&snapshot.cursor.seq)?;
        self.snapshot = Some(snapshot);
        Ok(())
    }

    pub fn changed(&mut self, message: &Value) -> Result<bool, Failure> {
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
        if next["cursor"]["epoch"] == current.cursor.epoch && sequence == Some(previous) {
            return Ok(false);
        }
        if next["cursor"]["epoch"] != current.cursor.epoch
            || sequence.is_none()
            || previous.checked_add(1) != sequence
        {
            self.snapshot = None;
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
            "questions.respond" | "approvals.respond" => self.can_respond(method, params, now),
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
