//! Ferron IPC v1. Only public projections belong here.
pub mod context;
pub mod effective;
pub mod g06;
pub mod g07;
pub mod g08;
pub mod git;
pub mod review;
use context::{Rules, RulesQuery};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, BufRead, Write};
use std::num::NonZeroU32;

pub const MAX_ID_BYTES: usize = 256;
pub const MAX: usize = 1 << 20;
pub fn read<T: DeserializeOwned>(input: &mut impl BufRead) -> io::Result<T> {
    let mut bytes = Vec::new();
    loop {
        let buf = input.fill_buf()?;
        if buf.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let n = buf.iter().position(|b| *b == b'\n').unwrap_or(buf.len());
        if n > MAX - bytes.len() {
            return Err(io::Error::other("limit_exceeded"));
        }
        let end = n < buf.len();
        bytes.extend_from_slice(buf.split_at(n).0);
        input.consume(n + usize::from(end));
        if end {
            break;
        }
    }
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(serde_json::from_str(text)?)
}

#[derive(Default)]
struct Frame(Vec<u8>);
impl Write for Frame {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > MAX - self.0.len() {
            return Err(io::Error::other("limit_exceeded"));
        }
        self.0.extend(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub fn write(out: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let mut frame = Frame::default();
    serde_json::to_writer(&mut frame, value)?;
    if frame.0.first() != Some(&b'{') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    out.write_all(&frame.0)?;
    out.write_all(b"\n")?;
    out.flush()
}

macro_rules! states {
    ($name:ident {$($state:ident),*}) => {
        #[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($state,)* #[serde(other)] Unknown }
    };
}
states!(Kind {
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
    StaleResult
});

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ErrorData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub reason: Option<String>,
    pub kind: Kind,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    pub data: ErrorData,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub enum Rpc {
    #[serde(rename = "2.0")]
    V2,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Request<T> {
    pub jsonrpc: Rpc,
    pub id: String,
    pub method: String,
    pub params: T,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Reply<T> {
    pub jsonrpc: Rpc,
    pub id: String,
    pub result: T,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Failure {
    pub jsonrpc: Rpc,
    pub id: String,
    pub error: RpcError,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Hello {
    pub client: String,
    pub min_version: String,
    pub max_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Limits {
    pub frame_bytes: u32,
    pub prompt_bytes: u32,
    pub title_bytes: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Welcome {
    pub version: String,
    pub app_version: String,
    pub capabilities: Vec<String>,
    pub limits: Limits,
}

impl Hello {
    #[must_use]
    pub fn supports_git(&self) -> bool {
        self.supports_minor(4)
    }
    #[must_use]
    pub fn supports_minor(&self, minor: u32) -> bool {
        fn version(s: &str) -> Option<(u32, u32)> {
            let (major, minor) = s.split_once('.')?;
            Some((major.parse().ok()?, minor.parse().ok()?))
        }
        version(&self.min_version).is_some_and(|v| v <= (1, minor))
            && version(&self.max_version).is_some_and(|v| v >= (1, minor))
    }
    pub fn negotiate(&self) -> Result<&'static str, Kind> {
        fn version(s: &str) -> Result<(u32, u32), Kind> {
            let (a, b) = s.split_once('.').ok_or(Kind::IncompatibleVersion)?;
            Ok((
                a.parse().map_err(|_| Kind::IncompatibleVersion)?,
                b.parse().map_err(|_| Kind::IncompatibleVersion)?,
            ))
        }
        let range = version(&self.min_version)?..=version(&self.max_version)?;
        if range.contains(&(1, 3)) {
            Ok("1.3")
        } else if range.contains(&(1, 2)) {
            Ok("1.2")
        } else if range.contains(&(1, 1)) {
            Ok("1.1")
        } else if range.contains(&(1, 0)) {
            Ok("1.0")
        } else {
            Err(Kind::IncompatibleVersion)
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ProjectId(pub String);
impl ProjectId {
    pub fn check(&self, other: &Self) -> Result<(), Kind> {
        if self == other && !self.0.is_empty() {
            Ok(())
        } else {
            Err(Kind::WrongProject)
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RunToken(pub String);
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct OperationId(pub uuid::Uuid);
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Counter(pub u64);
impl JsonSchema for Counter {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Counter".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({"type":"string","pattern":"^[0-9]+$","description":"Decimal u64"})
    }
}
impl TryFrom<String> for Counter {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.starts_with('+') {
            return Err("invalid counter");
        }
        s.parse().map(Self).map_err(|_| "invalid counter")
    }
}
impl From<Counter> for String {
    fn from(v: Counter) -> Self {
        v.0.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Cursor {
    pub epoch: String,
    pub seq: Counter,
}

states!(AccessState {
    Pending,
    Granted,
    Denied,
    Expired,
    Revoked,
    DesktopRequired
});

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AccessRequest {
    pub root: String,
    pub operation_id: OperationId,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct SessionRequest(pub AccessRequest);
impl Method for SessionRequest {
    type Output = Access;
    const NAME: &'static str = "access.session";
    const CAPABILITY: &'static str = "access.session";
    fn project(&self) -> Option<&ProjectId> {
        None
    }
    fn check(&self, r: &Access) -> Result<(), Kind> {
        self.0.check(r)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AccessStatus {
    pub request_id: String,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct Bind {
    pub root: String,
    pub operation_id: OperationId,
    pub binding_id: String,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct Revoke {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub binding_id: String,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct Access {
    pub request_id: String,
    pub state: AccessState,
    pub deadline: Option<String>,
    pub project_id: Option<ProjectId>,
    pub binding_id: Option<String>,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Resolve {
    pub root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Resolved {
    pub project_id: ProjectId,
    pub canonical_root: String,
    pub actual_root: String,
    pub repository_id: String,
    pub confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Subscribe {
    pub project_id: ProjectId,
}

states!(TaskStatus {
    Planned,
    NeedsReview,
    Accepted,
    Deferred
});
states!(RunState {
    Running,
    Completed,
    Failed,
    Interrupted
});
states!(Decision { Question, Approval });
states!(QueueState { Waiting, Paused });

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Card {
    /// Original task for a linked second opinion (IPC 1.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opinion_of: Option<String>,
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    pub revision: Counter,
    pub archived: bool,
    pub allowed_actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Active {
    pub task_id: String,
    pub run_token: RunToken,
    pub run: Option<NonZeroU32>,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Choice {
    pub label: String,
    pub description: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Question {
    pub header: String,
    pub text: String,
    pub options: Vec<Choice>,
    pub multiple: bool,
    pub free_input: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Pending {
    /// A non-actionable notification. No partial tool or question data is exposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details_error: Option<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Counter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Question>,
    pub task_id: String,
    pub run_token: RunToken,
    pub request_id: String,
    pub kind: Decision,
    pub text: String,
    pub deadline: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Queued {
    pub task_id: String,
    pub state: QueueState,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupied_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Attempt {
    /// Original confirmed context operation. Never inferred for legacy runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    pub task_id: String,
    pub run: NonZeroU32,
    pub step: NonZeroU32,
    pub state: RunState,
    pub retry_of: Option<NonZeroU32>,
    pub rework_of: Option<NonZeroU32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct View {
    pub project_id: ProjectId,
    pub cursor: Cursor,
    pub tasks: Vec<Card>,
    pub queue: Vec<Queued>,
    pub active: Vec<Active>,
    pub pending: Vec<Pending>,
    pub results: Vec<Attempt>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub enum EventMethod {
    #[serde(rename = "events.changed")]
    Changed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    pub jsonrpc: Rpc,
    pub method: EventMethod,
    pub params: View,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Create {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub title: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskOptions {
    pub mode: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Edit {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub prompt: Option<String>,
    pub options: Option<TaskOptions>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OperationGet {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Retry {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub rules_revision: Counter,
    pub preview_id: String,
    pub run: NonZeroU32,
    pub instructions: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Resume {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub rules_revision: Counter,
    pub preview_id: String,
    pub instructions: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Preview {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub action: Option<String>,
    pub run: Option<NonZeroU32>,
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Plan {
    pub project_id: ProjectId,
    pub task_id: String,
    pub preview_id: String,
    pub rules_revision: Counter,
    pub prompt: String,
    pub agent: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub policy: String,
    pub base: String,
    pub revision: Option<Counter>,
    pub allowed_actions: Option<Vec<String>>,
    pub wait_reason: Option<String>,
    pub occupied_by: Option<String>,
    pub last_run: Option<NonZeroU32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Start {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub rules_revision: Counter,
    pub preview_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    pub project_id: ProjectId,
    pub task_id: String,
    pub operation_id: OperationId,
    pub expected_revision: Counter,
    pub run_token: RunToken,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Archive {
    pub project_id: ProjectId,
    pub task_id: String,
    pub operation_id: OperationId,
    pub expected_revision: Counter,
    pub archived: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Approvals {
    pub project_id: ProjectId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalsReply {
    pub project_id: ProjectId,
    pub pending: Vec<Pending>,
}
impl Response for ApprovalsReply {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Approve {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub request_id: String,
    pub run_token: RunToken,
    pub allow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum QuestionReply {
    Single(String),
    Group(Vec<String>),
}
impl From<String> for QuestionReply {
    fn from(value: String) -> Self {
        Self::Single(value)
    }
}
impl From<&str> for QuestionReply {
    fn from(value: &str) -> Self {
        Self::Single(value.into())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Answer {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub request_id: String,
    pub run_token: RunToken,
    pub answer: QuestionReply,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GetResult {
    pub project_id: ProjectId,
    pub task_id: String,
    pub run: NonZeroU32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Saved {
    pub project_id: ProjectId,
    pub attempt: Attempt,
    pub sha: String,
    pub path: String,
    pub time: String,
    pub mode: String,
    pub diff: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Rework {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub run: NonZeroU32,
    pub instructions: String,
    pub rules_revision: Counter,
    pub preview_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Receipt {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub task: Card,
    pub active: Option<Active>,
}

impl Card {
    pub fn restrict_actions(&mut self) {
        if self.status == TaskStatus::Unknown {
            self.allowed_actions.clear();
        }
    }
}

/// Apply forward-compatibility rules before exposing a reply to the host.
pub trait Response {
    fn restrict_actions(&mut self) {}
    fn invalidates_view(&self) -> bool {
        false
    }
}
impl Response for Welcome {}
impl Response for Plan {}
impl Response for Resolved {}
impl Response for Saved {}
impl Response for Access {
    fn invalidates_view(&self) -> bool {
        self.state != AccessState::Granted || !self.actions.iter().any(|a| a == "tasks.read")
    }
}
impl Response for Receipt {
    fn restrict_actions(&mut self) {
        self.task.restrict_actions();
    }
}
impl Response for View {
    fn restrict_actions(&mut self) {
        for task in &mut self.tasks {
            task.restrict_actions();
        }
    }
}

impl Receipt {
    fn verify(
        &self,
        operation: &OperationId,
        task: Option<&str>,
        token: Option<&RunToken>,
    ) -> Result<(), Kind> {
        if self.operation_id != *operation {
            return Err(Kind::OperationConflict);
        }
        if task.is_some_and(|id| id != self.task.task_id) {
            return Err(Kind::StaleRevision);
        }
        if let Some(active) = &self.active
            && (active.task_id != self.task.task_id
                || token.is_some_and(|t| t != &active.run_token))
        {
            return Err(Kind::StaleRun);
        }
        Ok(())
    }
}

fn correlate(matches: bool, kind: Kind) -> Result<(), Kind> {
    if matches { Ok(()) } else { Err(kind) }
}

/// The same registry drives typed calls and the published schema index.
pub trait Method: Serialize + DeserializeOwned + JsonSchema {
    const REVIEW_V1_6: bool = false;
    type Output: Response + DeserializeOwned + Serialize + JsonSchema;
    const NAME: &'static str;
    const CAPABILITY: &'static str;
    fn project(&self) -> Option<&ProjectId>;
    fn check(&self, reply: &Self::Output) -> Result<(), Kind>;
}
fn schema<M: Method>() -> serde_json::Value {
    let mut request = serde_json::json!(schemars::schema_for!(Request<M>));
    if let Some(method) = request.pointer_mut("/properties/method") {
        *method = serde_json::json!({"const":M::NAME});
    }
    let mut method = serde_json::json!({
        "request": request,
        "response": schemars::schema_for!(Reply<M::Output>),
        "capability": M::CAPABILITY
    });
    if M::CAPABILITY == "context"
        && let Some(map) = method.as_object_mut()
    {
        map.insert("min_version".into(), serde_json::json!("1.2"));
        map.insert(
            "grants".into(),
            serde_json::json!(["tasks.read", "tasks.write"]),
        );
    }
    if M::NAME == "tasks.preview"
        && M::CAPABILITY == "tasks.write"
        && let Some(map) = method.as_object_mut()
    {
        map.insert("context".into(), schema::<context::ContextPreview>());
    }
    if M::CAPABILITY == "tasks.write"
        && matches!(M::NAME, "tasks.preview" | "tasks.start")
        && let Some(map) = method.as_object_mut()
    {
        map.insert(
            "confirm".into(),
            if M::NAME == "tasks.preview" {
                schema::<context::ConfirmPreview>()
            } else {
                schema::<context::ConfirmStart>()
            },
        );
    }
    if M::CAPABILITY == "tasks.write"
        && matches!(M::NAME, "tasks.preview" | "queue.enqueue")
        && let Some(fields) = method.as_object_mut()
    {
        fields.insert(
            "enqueue".into(),
            if M::NAME == "tasks.preview" {
                schema::<context::EnqueuePreview>()
            } else {
                schema::<context::ConfirmEnqueue>()
            },
        );
    }
    if matches!(M::CAPABILITY, "context.confirm" | "context.enqueue")
        && let Some(map) = method.as_object_mut()
    {
        map.insert("min_version".into(), serde_json::json!("1.3"));
        map.insert(
            "grants".into(),
            serde_json::json!(["tasks.read", "tasks.write"]),
        );
        if M::CAPABILITY == "context.enqueue" {
            map.insert(
                "requires".into(),
                serde_json::json!([
                    "context",
                    "context.confirm",
                    "context.snapshot",
                    "context.enqueue"
                ]),
            );
        }
        if M::NAME == "tasks.preview" {
            context::constrain_schema(&mut method);
        } else if let Some(id) = method.pointer_mut(if M::NAME == "queue.enqueue" {
            "/request/$defs/ConfirmEnqueue/properties/preview_id"
        } else {
            "/request/$defs/ConfirmStart/properties/preview_id"
        }) {
            *id = serde_json::json!({"type":"string","pattern":r"^context:confirm:\S+$"});
        }
    }
    if M::CAPABILITY == "context.enqueue" && M::NAME == "queue.enqueue" {
        // An omitted Option and explicit null both mean no attempt was admitted.
        if let Some(fields) = method
            .pointer_mut("/response/$defs/Receipt/properties")
            .and_then(serde_json::Value::as_object_mut)
        {
            fields.insert(
                "active".into(),
                serde_json::json!({"type":"null","default":null}),
            );
        }
    }
    if M::NAME == "operations.get"
        && let Some(map) = method.as_object_mut()
    {
        map.insert(
            "capability_any_of".into(),
            serde_json::json!(["tasks.write", "interactions"]),
        );
        map.insert(
            "receipt_grants".into(),
            serde_json::json!({
              "tasks.*":["tasks.read","tasks.write"],
              "queue.*":["tasks.read","tasks.write"],
              "messages.*":["tasks.read","tasks.write","messages"],
              "approvals.respond":["tasks.read","interactions"],
              "questions.respond":["tasks.read","interactions"]
            }),
        );
    }
    if M::NAME == "tasks.preview" && M::CAPABILITY == "context" {
        context::constrain_schema(&mut method);
    }
    method
}

macro_rules! methods {
    ($($ty:ident => $out:ident, $name:literal, $cap:literal $(, $field:ident)? $(=> $verify:expr)?; )*) => {
        $(impl Method for $ty {
            type Output = $out;
            const NAME: &'static str = $name;
            const CAPABILITY: &'static str = $cap;
            fn project(&self) -> Option<&ProjectId> {
                methods!(@scope self $(, $field)?)
            }
            fn check(&self, _reply: &Self::Output) -> Result<(), Kind> {
                $(methods!(@check self, _reply, $out, $field);)?
                $($verify(self, _reply)?;)?
                Ok(())
            }
        })*

        #[must_use]
        pub fn schemas() -> serde_json::Value {
            let mut index=serde_json::json!({
                "version": "1.0", "ready": ["projects.rules","system.hello", "access.request", "access.status", "access.bind", "access.revoke", "projects.resolve", "events.subscribe", "events.changed", "system.health", "projects.list", "agents.list", "tasks.list", "tasks.get", "queue.list", "worktrees.list", "tasks.create", "tasks.edit", "tasks.preview", "tasks.start", "tasks.retry", "tasks.resume", "operations.get", "queue.enqueue", "queue.dequeue", "queue.resume", "messages.list", "messages.enqueue", "messages.edit", "messages.move", "messages.remove", "messages.resume","tasks.stop","tasks.archive","approvals.list","approvals.respond","questions.respond"],
                "methods": { $($name: schema::<$ty>()),* },
                "error": schemars::schema_for!(Failure),
                "events.changed": schemars::schema_for!(Event)
            });
            if let Some(fields)=index.as_object_mut(){fields.insert("review".into(),review::schemas());}
            index
        }
    };
    (@check $s:ident, $r:ident, Access, $field:ident) => {
        if let Some(id) = &$r.$field { $s.$field.check(id)?; }
    };
    (@check $s:ident, $r:ident, $out:ident, $field:ident) => {
        $s.$field.check(&$r.$field)?;
    };
    (@scope $s:ident, $field:ident) => { Some(&$s.$field) };
    (@scope $s:ident) => { None };
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentLimits {
    pub parallel: u32,
    pub prompt_bytes: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    pub backend: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<AgentLimits>,
}
impl AgentInfo {
    /// Check the current configured offer. The owner revalidates it before saving.
    #[must_use]
    pub fn supports_options(&self, options: &TaskOptions) -> bool {
        self.state == "available"
            && self.cli.as_deref().is_some_and(|p| !p.trim().is_empty())
            && context::supports_options(&self.backend, self.model.as_deref(), options)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Health {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HealthReply {
    pub ok: bool,
}
impl Response for HealthReply {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Projects {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProjectsReply {
    pub projects: Vec<Resolved>,
}
impl Response for ProjectsReply {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Agents {
    pub project_id: ProjectId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentsReply {
    pub project_id: ProjectId,
    pub agents: Vec<AgentInfo>,
}
impl Response for AgentsReply {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Tasks {
    pub project_id: ProjectId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TasksReply {
    pub project_id: ProjectId,
    pub tasks: Vec<Card>,
}
impl Response for TasksReply {
    fn restrict_actions(&mut self) {
        for t in &mut self.tasks {
            t.restrict_actions();
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GetTask {
    pub project_id: ProjectId,
    pub task_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PreparedCheckout {
    pub task_id: String,
    pub revision: Counter,
    pub rules_revision: Counter,
    pub repository_id: String,
    pub actual_root: String,
    pub mode: String,
    pub branch: String,
    pub sha: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GetTaskReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub opinion_result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub workspace_result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared: Option<PreparedCheckout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<TaskOptions>,
    pub project_id: ProjectId,
    pub task: Card,
}
impl GetTaskReply {
    fn matches_task(&self, id: &str) -> bool {
        self.task.task_id == id
            && self
                .opinion_result
                .as_ref()
                .is_none_or(|v| self.task.opinion_of.is_some() && !v.trim().is_empty())
            && self.workspace_result.as_ref().is_none_or(|v| {
                self.task.opinion_of.is_none()
                    && self.prepared.is_none()
                    && self.git_mode.as_deref() == Some("workspace")
                    && !v.trim().is_empty()
                    && self
                        .attempts
                        .last()
                        .is_some_and(|a| a.state == RunState::Completed && a.operation_id.is_some())
            })
            && self.attempts.iter().all(|a| a.task_id == id)
            && self.prepared.as_ref().is_none_or(|p| {
                p.task_id == id
                    && p.revision.0 == self.task.revision.0
                    && !p.repository_id.is_empty()
                    && review::checkout_path(&p.actual_root)
                    && !p.branch.trim().is_empty()
                    && git::sha(&p.sha)
                    && matches!(p.mode.as_str(), "shared" | "isolated")
                    && self.git_mode.as_ref() == Some(&p.mode)
                    && self.prompt.is_some()
                    && self.options.is_some()
                    && self.attempts.is_empty()
            })
    }
}
impl Response for GetTaskReply {
    fn restrict_actions(&mut self) {
        self.task.restrict_actions();
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Queue {
    pub project_id: ProjectId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct QueueReply {
    pub project_id: ProjectId,
    pub queue: Vec<Queued>,
}
impl Response for QueueReply {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Worktrees {
    pub project_id: ProjectId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorktreesReply {
    pub project_id: ProjectId,
    pub worktrees: Vec<Resolved>,
}
impl Response for WorktreesReply {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MessagesReply {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub project_id: ProjectId,
    pub task_id: String,
    pub revision: Counter,
    pub rules_revision: Counter,
    pub messages: Vec<String>,
    pub paused: bool,
    pub allowed_actions: Vec<String>,
}
impl Response for MessagesReply {}
impl MessagesList {
    fn verify_page(&self, r: &MessagesReply) -> Result<(), Kind> {
        correlate(self.task_id == r.task_id, Kind::WrongProject)?;
        correlate(
            self.expected_revision.is_none_or(|v| v.0 == r.revision.0),
            Kind::StaleRevision,
        )?;
        let offset = self.offset.unwrap_or_default();
        let end = offset
            .checked_add(r.messages.len())
            .ok_or(Kind::LimitExceeded)?;
        correlate(
            r.offset.unwrap_or_default() == offset
                && end <= 32
                && r.messages.len() <= self.limit.unwrap_or(32)
                && r.next_offset
                    .is_none_or(|next| next == end && next > offset && next < 32),
            Kind::Unavailable,
        )
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueEnqueue {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
    pub rules_revision: Counter,
    pub preview_id: String,
    pub instructions: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueDequeue {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueResume {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
    pub rules_revision: Counter,
    pub preview_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagesList {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Counter>,
    pub project_id: ProjectId,
    pub task_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagesEnqueue {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
    pub rules_revision: Counter,
    pub preview_id: String,
    pub instructions: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagesEdit {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
    pub rules_revision: Counter,
    pub preview_id: String,
    pub instructions: String,
    pub index: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagesMove {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
    pub index: usize,
    pub to: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagesRemove {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
    pub index: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagesResume {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub operation_id: OperationId,
    pub rules_revision: Counter,
    pub preview_id: String,
}
methods! {
RulesQuery => Rules, "projects.rules", "context", project_id;
QueueEnqueue => Receipt, "queue.enqueue", "tasks.write", project_id => |q:&QueueEnqueue,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
QueueDequeue => Receipt, "queue.dequeue", "tasks.write", project_id => |q:&QueueDequeue,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
QueueResume => Receipt, "queue.resume", "tasks.write", project_id => |q:&QueueResume,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
MessagesList => MessagesReply, "messages.list", "messages", project_id => |q:&MessagesList,r:&MessagesReply| q.verify_page(r);
MessagesEnqueue => Receipt, "messages.enqueue", "messages", project_id => |q:&MessagesEnqueue,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
MessagesEdit => Receipt, "messages.edit", "messages", project_id => |q:&MessagesEdit,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
MessagesMove => Receipt, "messages.move", "messages", project_id => |q:&MessagesMove,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
MessagesRemove => Receipt, "messages.remove", "messages", project_id => |q:&MessagesRemove,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
MessagesResume => Receipt, "messages.resume", "messages", project_id => |q:&MessagesResume,r:&Receipt| r.verify(&q.operation_id,Some(&q.task_id),None);
Health => HealthReply, "system.health", "";
Projects => ProjectsReply, "projects.list", "tasks.read";
Agents => AgentsReply, "agents.list", "tasks.read", project_id;
Tasks => TasksReply, "tasks.list", "tasks.read", project_id;
GetTask => GetTaskReply, "tasks.get", "tasks.read", project_id => |q:&GetTask,r:&GetTaskReply| correlate(r.matches_task(&q.task_id),Kind::WrongProject);
Queue => QueueReply, "queue.list", "tasks.read", project_id;
Worktrees => WorktreesReply, "worktrees.list", "tasks.read", project_id => |q:&Worktrees,r:&WorktreesReply| correlate(r.worktrees.iter().all(|w|w.confirmed && w.project_id==q.project_id),Kind::WrongProject);
Hello => Welcome, "system.hello", "";
AccessRequest => Access, "access.request", "";
AccessStatus => Access, "access.status", ""
    => |q: &AccessStatus, r: &Access| correlate(q.request_id == r.request_id, Kind::AccessDenied);
Bind => Access, "access.bind", ""
    => |q: &Bind, r: &Access| correlate(r.binding_id.as_ref().is_none_or(|id|id == &q.binding_id), Kind::AccessDenied);
Revoke => Access, "access.revoke", "", project_id;
Resolve => Resolved, "projects.resolve", "tasks.read"
    => |q: &Resolve, r: &Resolved| correlate(r.confirmed && r.actual_root == q.root, Kind::WrongProject);
Subscribe => View, "events.subscribe", "tasks.read", project_id;
Create => Receipt, "tasks.create", "tasks.write", project_id
    => |q: &Create, r: &Receipt| r.verify(&q.operation_id, None, None);
Edit => Receipt, "tasks.edit", "tasks.write", project_id
    => |q: &Edit, r: &Receipt| r.verify(&q.operation_id, Some(&q.task_id), None);
Retry => Receipt, "tasks.retry", "tasks.write", project_id
    => |q: &Retry, r: &Receipt| r.verify(&q.operation_id, Some(&q.task_id), None);
Resume => Receipt, "tasks.resume", "tasks.write", project_id
    => |q: &Resume, r: &Receipt| r.verify(&q.operation_id, Some(&q.task_id), None);
OperationGet => Receipt, "operations.get", "tasks.write", project_id
    => |q: &OperationGet, r: &Receipt| r.verify(&q.operation_id, None, None);
Preview => Plan, "tasks.preview", "tasks.write", project_id
    => |q: &Preview, r: &Plan| correlate(q.task_id == r.task_id, Kind::StaleRevision);
Start => Receipt, "tasks.start", "tasks.write", project_id
    => |q: &Start, r: &Receipt| r.verify(&q.operation_id, Some(&q.task_id), None);
Stop => Receipt, "tasks.stop","tasks.write",project_id => |q:&Stop,r:&Receipt|{
r.verify(&q.operation_id,Some(&q.task_id),None)?;
correlate(r.active.is_none() && r.task.revision.0==q.expected_revision.0,Kind::StaleRun)
};
Archive => Receipt,"tasks.archive","tasks.write",project_id => |q:&Archive,r:&Receipt|{
r.verify(&q.operation_id,Some(&q.task_id),None)?;
correlate(r.active.is_none() && r.task.archived==q.archived,Kind::StaleRevision)
};
Approvals => ApprovalsReply,"approvals.list","interactions",project_id => |_q:&Approvals,r:&ApprovalsReply|correlate(r.pending.iter().all(|p|p.kind==Decision::Approval),Kind::Unsupported);
Approve => Receipt, "approvals.respond", "interactions", project_id
    => |q: &Approve, r: &Receipt| r.verify(&q.operation_id, Some(&q.task_id), Some(&q.run_token));
Answer => Receipt, "questions.respond", "interactions", project_id
    => |q: &Answer, r: &Receipt| r.verify(&q.operation_id, Some(&q.task_id), Some(&q.run_token));
GetResult => Saved, "results.get", "review", project_id
    => |q: &GetResult, r: &Saved| correlate(q.task_id == r.attempt.task_id && q.run == r.attempt.run, Kind::StaleResult);
Rework => Receipt, "tasks.rework", "review", project_id
    => |q: &Rework, r: &Receipt| r.verify(&q.operation_id, Some(&q.task_id), None);
}

// Session proofs must never appear in nested Request/Reply diagnostics.
macro_rules! redacted_debug {
    ($($ty:ident),*) => {$(
        impl std::fmt::Debug for $ty {
            fn fmt(&self, f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
                f.debug_struct(stringify!($ty)).finish_non_exhaustive()
            }
        }
    )*};
}
redacted_debug!(Bind, Revoke, Access);
