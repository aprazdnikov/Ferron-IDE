//! Project-scoped GitLab automation in IPC 1.9.
use super::{Counter, Kind, Method, OperationId, ProjectId, Response, schema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

macro_rules! record {
 ($name:ident {$($field:ident:$ty:ty),*}) => {
 #[derive(Clone,Debug,Serialize,Deserialize,JsonSchema)]
 pub struct $name {$(pub $field:$ty),*}
 };
}
record!(List {
    project_id: ProjectId
});
record!(Get {
    project_id: ProjectId,
    job_id: String
});
record!(Catalog {project_id:ProjectId,jobs:Vec<Job>});
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct Position {
    pub old_path: String,
    pub new_path: String,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
}
record!(Finding {index:usize,body:String,position:Option<Position>,state:String,url:Option<String>});
record!(Job {
 project_id:ProjectId,job_id:String,revision:Counter,host:String,repository:String,root:String,
 kind:String,event_id:String,version:String,url:String,source_branch:Option<String>,target_branch:Option<String>,
 base_sha:Option<String>,start_sha:Option<String>,head_sha:String,status:String,reason:Option<String>,
 policy:String,author:Option<String>,summary:String,findings:Vec<Finding>,allowed_actions:Vec<String>,
 stale:bool,verified:bool
});
record!(Edit {index:usize,body:String,position:Option<Position>});
record!(Draft {
    prompt: String,
    source: String,
    sha: String
});
record!(Receipt {project_id:ProjectId,job_id:String,operation_id:OperationId,action:String,version:String,revision:Counter,status:String,draft:Option<Draft>});
macro_rules! mutation{
 ($name:ident,$method:literal,$cap:literal,$status:literal,$($field:ident:$ty:ty),*)=>{
 record!($name {project_id:ProjectId,job_id:String,expected_revision:Counter,version:String,operation_id:OperationId $(,$field:$ty)*});
 impl Method for $name{
 type Output=Receipt;
 const NAME:&'static str=$method;
 const CAPABILITY:&'static str=$cap;
 fn project(&self)->Option<&ProjectId>{Some(&self.project_id)}
 fn check(&self,r:&Receipt)->Result<(),Kind>{
 self.project_id.check(&r.project_id)?;
 if !self.valid_request() || self.operation_id!=r.operation_id || self.operation_id.0.is_nil() || self.job_id.is_empty() || self.job_id!=r.job_id || self.version.is_empty() || self.version!=r.version || r.action!=Self::NAME || r.status!=$status ||
 self.expected_revision.0.checked_add(u64::from(Self::NAME!="automation.create_task"))!=Some(r.revision.0) ||
 !match &r.draft {Some(d)=>Self::NAME=="automation.create_task" && !d.prompt.trim().is_empty() && pipeline_url(&d.source) && sha(&d.sha)&& self.version.split(':').next()==Some(&d.sha),None=>Self::NAME!="automation.create_task"}{
 return Err(Kind::StaleResult)
 }
 Ok(())
 }
 }
 };
}
mutation!(Stop, "automation.stop", "automation.read", "stopped",);
mutation!(
    CreateTask,
    "automation.create_task",
    "automation.read",
    "draft",
);
mutation!(Publish,"automation.publish","automation.publish","accepted",author:String,findings:Vec<Edit>);
record!(ReceiptQuery {
    project_id: ProjectId,
    job_id: String,
    operation_id: OperationId,
    action: String
});
impl Method for ReceiptQuery {
    type Output = Receipt;
    const NAME: &'static str = "automation.receipt";
    const CAPABILITY: &'static str = "automation.read";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &Receipt) -> Result<(), Kind> {
        self.project_id.check(&r.project_id)?;
        let valid = match (self.action.as_str(), r.status.as_str(), &r.draft) {
            (Stop::NAME, "stopped", None) | (Publish::NAME, "accepted", None) => true,
            (CreateTask::NAME, "draft", Some(d)) => {
                !d.prompt.trim().is_empty()
                    && pipeline_url(&d.source)
                    && sha(&d.sha)
                    && r.version.split(':').next() == Some(&d.sha)
            }
            _ => false,
        };
        if !valid
            || self.operation_id.0.is_nil()
            || self.operation_id != r.operation_id
            || self.job_id.is_empty()
            || self.job_id != r.job_id
            || self.action != r.action
            || r.version.is_empty()
            || r.revision.0 == 0
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}
/// Compare the complete opaque identifier before restoring a local binding.
#[must_use]
pub fn local_profile(w: &super::Welcome) -> Option<&str> {
    if w.version != "1.9"
        || w.capabilities
            .iter()
            .any(|c| c == "remote" || c.starts_with("remote.profile."))
    {
        return None;
    }
    let mut ids = w
        .capabilities
        .iter()
        .filter(|c| c.starts_with("local.profile."));
    let id = ids.next()?;
    let hash = id.strip_prefix("local.profile.")?;
    (ids.next().is_none()
        && hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
    .then_some(id.as_str())
}
impl Response for Job {}
impl Response for Receipt {}
impl Response for Catalog {}
fn sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}
fn number(s: &str) -> bool {
    s.parse::<u64>().is_ok_and(|n| n != 0 && n.to_string() == s)
}
fn path(s: &str) -> bool {
    !s.contains('\\')
        && !s.chars().any(char::is_control)
        && s.split('/').all(|c| !matches!(c, "" | "." | ".."))
}
#[must_use]
pub fn ci_status(status: &str) -> bool {
    matches!(
        status,
        "pending"
            | "queued"
            | "running"
            | "review"
            | "publishing"
            | "done"
            | "skipped"
            | "cancelled"
            | "failed"
    )
}

/// Canonical GitLab instance, optionally mounted below the origin.
#[must_use]
pub fn gitlab_host(s: &str) -> bool {
    url::Url::parse(s).is_ok_and(|u| {
        u.host().is_some()
            && !s.contains(['@', '%', '\\'])
            && (u.path() == "/" || u.path().strip_prefix('/').is_some_and(path))
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && u.as_str().trim_end_matches('/') == s
            && (u.scheme() == "https"
                || u.scheme() == "http"
                    && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
    })
}
fn pipeline_url(s: &str) -> bool {
    s.rsplit_once("/-/pipelines/").is_some_and(|(base, id)| {
        number(id) && gitlab_host(base) && url::Url::parse(base).is_ok_and(|u| u.path().len() > 1)
    })
}
fn body(s: &str) -> bool {
    !s.trim().is_empty()
        && s.len() <= 16384
        && !s
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}
impl Position {
    #[must_use]
    pub fn valid(&self) -> bool {
        path(&self.old_path)
            && path(&self.new_path)
            && matches!(
                (self.old_line, self.new_line),
                (Some(1..), None | Some(1..)) | (None, Some(1..))
            )
    }
}
impl Stop {
    fn valid_request(&self) -> bool {
        !self.version.is_empty()
    }
}
impl CreateTask {
    fn valid_request(&self) -> bool {
        self.version
            .split_once(':')
            .is_some_and(|(h, t)| sha(h) && t.parse::<jiff::Timestamp>().is_ok())
    }
}
impl Publish {
    #[must_use]
    pub fn valid_request(&self) -> bool {
        let mut indices = BTreeSet::new();
        number(&self.author)
            && !self.findings.is_empty()
            && self.findings.iter().all(|f| {
                indices.insert(f.index)
                    && body(&f.body)
                    && f.position.as_ref().is_none_or(Position::valid)
            })
    }
}
impl Job {
    fn valid(&self, list: bool) -> bool {
        let mr = self.kind == "merge_request";
        let kind = if mr { "merge_requests" } else { "pipelines" };
        let expected = format!(
            "{}/{}/-/{kind}/{}",
            self.host, self.repository, self.event_id
        );
        !self.job_id.trim().is_empty()
            && (ci_status(&self.status) || self.status == "stale")
            && number(&self.event_id)
            && path(&self.repository)
            && !self.repository.contains(['?', '#', '%'])
            && self.root.strip_prefix('/').is_some_and(path)
            && gitlab_host(&self.host)
            && self.url == expected
            && sha(&self.head_sha)
            && self.author.as_deref().is_none_or(number)
            && (if let (Some(b), Some(s)) = (&self.base_sha, &self.start_sha) {
                mr && sha(b) && sha(s) && self.version == format!("{b}:{s}:{}", self.head_sha)
            } else {
                self.kind == "failed_pipeline"
                    && self.base_sha.is_none()
                    && self.start_sha.is_none()
                    && self.version.split_once(':').is_some_and(|(h, t)| {
                        h == self.head_sha && t.parse::<jiff::Timestamp>().is_ok()
                    })
            })
            && matches!(self.policy.as_str(), "manual" | "automatic" | "local")
            && self.findings.iter().enumerate().all(|(i, f)| {
                i == f.index
                    && body(&f.body)
                    && f.position.as_ref().is_none_or(Position::valid)
                    && match f.state.as_str() {
                        "published" => {
                            mr && f
                                .url
                                .as_deref()
                                .and_then(|u| u.strip_prefix(&format!("{}#note_", self.url)))
                                .is_some_and(number)
                        }
                        "available" | "pending" | "uncertain" | "failed" => f.url.is_none(),
                        _ => false,
                    }
            })
            && self.allowed_actions.iter().all(|a| match a.as_str() {
                "automation.get" => true,
                _ if list || self.stale || self.status == "stale" => false,
                "automation.stop" => {
                    matches!(self.status.as_str(), "pending" | "queued" | "running")
                }
                "automation.publish" => {
                    self.verified
                        && mr
                        && self.policy != "local"
                        && self.author.is_some()
                        && matches!(self.status.as_str(), "review" | "failed")
                        && self
                            .findings
                            .iter()
                            .any(|f| matches!(f.state.as_str(), "available" | "failed"))
                        && !self
                            .findings
                            .iter()
                            .any(|f| matches!(f.state.as_str(), "uncertain" | "pending"))
                }
                "automation.create_task" => self.verified && !mr && ci_status(&self.status),
                _ => false,
            })
    }
}

pub const PAGE_BYTES: usize = 960 * 1024;
pub const PAGE_COUNT: usize = 64;
record!(Page {project_id:ProjectId,offset:u32,snapshot:Option<String>});
record!(PageReply {project_id:ProjectId,offset:u32,snapshot:String,jobs:Vec<Job>,next_offset:Option<u32>});
impl Response for PageReply {}
impl Method for Page {
    type Output = PageReply;
    const NAME: &'static str = "automation.page";
    const CAPABILITY: &'static str = "automation.read";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &PageReply) -> Result<(), Kind> {
        if serde_json::to_vec(r).map_err(|_| Kind::StaleResult)?.len() > PAGE_BYTES {
            return Err(Kind::LimitExceeded);
        }
        self.project_id.check(&r.project_id)?;
        let mut ids = BTreeSet::new();
        let count = u32::try_from(r.jobs.len()).map_err(|_| Kind::LimitExceeded)?;
        let end = self.offset.checked_add(count).ok_or(Kind::LimitExceeded)?;
        if r.offset != self.offset
            || r.snapshot.len() != 64
            || !r
                .snapshot
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            || (self.offset == 0) != self.snapshot.is_none()
            || self.snapshot.as_ref().is_some_and(|s| s != &r.snapshot)
            || (r.jobs.is_empty() && (r.offset != 0 || r.next_offset.is_some()))
            || r.next_offset.is_some_and(|n| n != end)
            || r.jobs.len() > PAGE_COUNT
            || !r
                .jobs
                .iter()
                .all(|j| j.project_id == self.project_id && ids.insert(&j.job_id) && j.valid(true))
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}
impl Method for List {
    type Output = Catalog;
    const NAME: &'static str = "automation.list";
    const CAPABILITY: &'static str = "automation.read";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &Catalog) -> Result<(), Kind> {
        self.project_id.check(&r.project_id)?;
        let mut ids = BTreeSet::new();
        if r.jobs
            .iter()
            .all(|j| j.project_id == self.project_id && ids.insert(&j.job_id) && j.valid(true))
        {
            Ok(())
        } else {
            Err(Kind::StaleResult)
        }
    }
}
impl Method for Get {
    type Output = Job;
    const NAME: &'static str = "automation.get";
    const CAPABILITY: &'static str = "automation.read";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &Job) -> Result<(), Kind> {
        self.project_id.check(&r.project_id)?;
        if self.job_id == r.job_id && r.valid(false) {
            Ok(())
        } else {
            Err(Kind::StaleResult)
        }
    }
}
#[must_use]
pub fn schemas() -> serde_json::Value {
    serde_json::json!({"version":"1.9","subscription":true,"optional":{"automation.page":"automation.pages"},"grants":{"automation.page":["tasks.read","automation.read"],"automation.list":["tasks.read","automation.read"],"automation.get":["tasks.read","automation.read"],"automation.stop":["tasks.read","automation.read","tasks.write"],"automation.create_task":["tasks.read","automation.read","tasks.write"],"automation.publish":["tasks.read","automation.read","automation.publish"]},"finding_states":["available","pending","published","uncertain","failed"],"job_states":["pending","queued","running","review","publishing","done","skipped","cancelled","stale","failed"],"methods":{
    Page::NAME:schema::<Page>(),List::NAME:schema::<List>(),Get::NAME:schema::<Get>(),Stop::NAME:schema::<Stop>(),Publish::NAME:schema::<Publish>(),CreateTask::NAME:schema::<CreateTask>()
    }})
}

#[must_use]
pub fn extension_schemas() -> serde_json::Value {
    use super::{SessionRequest, g06::TemplateReceipt};
    serde_json::json!({
        "version":"1.9",
        "local_profile":"^local[.]profile[.][0-9a-f]{64}$",
        "subscription":{"automation.receipt":true,"access.session":false,"templates.receipt":true},
        "optional":{"automation.receipt":"automation.receipt","access.session":"access.session","templates.receipt":"templates.receipt"},
        "action_grants":{"automation.stop":"tasks.write","automation.create_task":"tasks.write","automation.publish":"automation.publish"},
        "grants":{"automation.receipt":["tasks.read","automation.read"],"access.session":[],"templates.receipt":["tasks.read","tasks.write","templates"]},
        "failure":schemars::schema_for!(super::Failure),
        "methods":{
            ReceiptQuery::NAME:schema::<ReceiptQuery>(),
            SessionRequest::NAME:schema::<SessionRequest>(),
            TemplateReceipt::NAME:schema::<TemplateReceipt>()
        }
    })
}
