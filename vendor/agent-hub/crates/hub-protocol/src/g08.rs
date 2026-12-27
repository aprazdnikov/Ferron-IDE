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
record!(List { project_id: ProjectId });
record!(Get { project_id: ProjectId, job_id: String });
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
record!(Draft { prompt: String, source: String, sha: String });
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
 if self.operation_id!=r.operation_id || self.operation_id.0.is_nil() || self.job_id.is_empty() || self.job_id!=r.job_id || self.version.is_empty() || self.version!=r.version || r.action!=Self::NAME || r.status!=$status ||
 self.expected_revision.0.checked_add(u64::from(Self::NAME!="automation.create_task"))!=Some(r.revision.0) ||
 !match &r.draft {Some(d)=>Self::NAME=="automation.create_task" && !d.prompt.trim().is_empty() && !d.source.is_empty() && sha(&d.sha)&& self.version.split(':').next()==Some(&d.sha),None=>Self::NAME!="automation.create_task"}{
 return Err(Kind::StaleResult)
 }
 Ok(())
 }
 }
 };
}
mutation!(Stop, "automation.stop", "automation.read", "stopped",);
mutation!(CreateTask, "automation.create_task", "automation.read", "draft",);
mutation!(Publish,"automation.publish","automation.publish","accepted",author:String,findings:Vec<Edit>);
impl Response for Job {}
impl Response for Receipt {}
impl Response for Catalog {}
fn sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}
impl Position {
    #[must_use]
    pub fn valid(&self) -> bool {
        [&self.old_path, &self.new_path]
            .iter()
            .all(|p| p.split('/').all(|c| !matches!(c, "" | "." | "..")))
            && matches!(
                (self.old_line, self.new_line),
                (Some(1..), None) | (None, Some(1..)) | (Some(1..), Some(1..))
            )
    }
}
impl Job {
    fn valid(&self, list: bool) -> bool {
        let mr = self.kind == "merge_request";
        !self.job_id.is_empty()
            && !self.repository.is_empty()
            && self.root.starts_with('/')
            && (self.host.starts_with("https://")
                || self.host.starts_with("http://127.0.0.1:")
                || self.host.starts_with("http://localhost:"))
            && self.url.starts_with(&format!("{}/", self.host))
            && sha(&self.head_sha)
            && (if let (Some(b), Some(s)) = (&self.base_sha, &self.start_sha) {
                mr && sha(b) && sha(s) && self.version == format!("{b}:{s}:{}", self.head_sha)
            } else {
                self.kind == "failed_pipeline"
                    && self.base_sha.is_none()
                    && self.start_sha.is_none()
                    && self.version.starts_with(&format!("{}:", self.head_sha))
            })
            && matches!(self.policy.as_str(), "manual" | "automatic" | "local")
            && self.findings.iter().enumerate().all(|(i, f)| {
                i == f.index
                    && f.position.as_ref().is_none_or(Position::valid)
                    && matches!(
                        f.state.as_str(),
                        "available" | "pending" | "published" | "uncertain" | "failed"
                    )
                    && f.url.as_ref().is_none_or(|u| {
                        f.state == "published" && u.starts_with(&format!("{}/", self.host))
                    })
            })
            && self.allowed_actions.iter().all(|a| match a.as_str() {
                "automation.get" => true,
                "automation.stop" => !list,
                "automation.publish" => {
                    !list
                        && self.verified
                        && !self.stale
                        && mr
                        && self.policy != "local"
                        && self.author.as_ref().is_some_and(|s| !s.is_empty())
                }
                "automation.create_task" => !list && self.verified && !self.stale && !mr,
                _ => false,
            })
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
        if self.job_id == r.job_id && r.valid(false) { Ok(()) } else { Err(Kind::StaleResult) }
    }
}
#[must_use]
pub fn schemas() -> serde_json::Value {
    serde_json::json!({"version":"1.9","subscription":true,"grants":{"automation.list":["tasks.read","automation.read"],"automation.get":["tasks.read","automation.read"],"automation.stop":["tasks.read","automation.read","tasks.write"],"automation.create_task":["tasks.read","automation.read","tasks.write"],"automation.publish":["tasks.read","automation.read","automation.publish"]},"finding_states":["available","pending","published","uncertain","failed"],"job_states":["pending","queued","running","review","publishing","done","skipped","cancelled","stale","failed"],"methods":{
    List::NAME:schema::<List>(),Get::NAME:schema::<Get>(),Stop::NAME:schema::<Stop>(),Publish::NAME:schema::<Publish>(),CreateTask::NAME:schema::<CreateTask>()
    }})
}
