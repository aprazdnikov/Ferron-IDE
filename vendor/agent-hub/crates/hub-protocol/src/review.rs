//! Versioned review surface. The two early v1 sketches remain separate types.
use super::{
    Attempt, Counter, Kind, Method, OperationId, ProjectId, Receipt, Response, correlate, schema,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

macro_rules! record {
 ($name:ident {$($field:ident:$ty:ty),*}) => {
 #[derive(Clone,Debug,Serialize,Deserialize,JsonSchema)]
 pub struct $name {$(pub $field:$ty),*}
 };
}
macro_rules! scoped {
 ($name:ident {$($field:ident:$ty:ty),*}) => {
 record!($name {project_id:ProjectId,task_id:String,run:NonZeroU32,snapshot_id:String $(,$field:$ty)*});
 };
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Old,
    New,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    RunDelta,
    AllChanges,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Complete,
    Empty,
    Unavailable,
    Truncated,
    Legacy,
}
record!(Get { project_id: ProjectId, task_id: String, run: NonZeroU32 });
record!(Artifact { id: String, path: String, size: u32, sha256: String, kind: String });
record!(Change {path:String,old_path:Option<String>,binary:bool,status:String});
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    pub path: String,
    pub side: Side,
    pub line: NonZeroU32,
    pub fragment: String,
    pub text: String,
}
record!(Check {command:Option<String>,passed:bool,output:String});
record!(RootIdentity { device: Counter, inode: Counter, birth_ns: Counter });
scoped!(Summary {root_identity:Option<RootIdentity>,attempt:Attempt,history:Vec<Attempt>,summary:String,revision:Counter,rules_revision:Counter,base:String,mode:String,repository_id:Option<String>,actual_root:Option<String>,branch:Option<String>,sha:Option<String>,started_at:Option<String>,finished_at:Option<String>,run_delta:State,all_changes:State,files:Vec<Change>,attachments:Vec<Artifact>,allowed_actions:Vec<String>});
scoped!(Diff { scope: Scope });
scoped!(Patch {scope:Scope,state:State,text:String,files:Vec<Change>});
scoped!(Checks {});
scoped!(Report {checks:Vec<Check>,review:String});
scoped!(File { artifact_id: String, offset: u32, limit: NonZeroU32 });
scoped!(Chunk { artifact_id: String, offset: u32, total: u32, hex: String });
scoped!(Preview {expected_revision:Counter,rules_revision:Counter,comments:Vec<Comment>});
record!(Execution {agent:String,cli:String,model:Option<String>,policy:String,approval:String,network:bool,checks:Vec<String>});
scoped!(Plan {execution:Option<Execution>,expected_revision:Counter,rules_revision:Counter,comments:Vec<Comment>,preview_id:String,prompt:String,allowed_actions:Vec<String>});
scoped!(Rework {expected_revision:Counter,rules_revision:Counter,comments:Vec<Comment>,preview_id:String,operation_id:OperationId});
scoped!(Accept { expected_revision: Counter, rules_revision: Counter, operation_id: OperationId });
impl Response for Summary {}
impl Response for Patch {}
impl Response for Report {}
impl Response for Chunk {}
impl Response for Plan {}

fn snapshot(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn chunks(q: &File, r: &Chunk) -> bool {
    q.artifact_id == r.artifact_id
        && q.offset == r.offset
        && q.limit.get() <= 65536
        && q.offset <= r.total
        && r.hex.len() as u64 == u64::from((r.total - q.offset).min(q.limit.get())) * 2
        && r.hex.bytes().all(|b| b.is_ascii_hexdigit())
}
macro_rules! calls {
 ($($request:ident => $reply:ident,$method:literal,|$q:ident,$r:ident|$check:expr;)*)=>{
 $(impl Method for $request {
 type Output=$reply;
 const NAME:&'static str=$method;
 const CAPABILITY:&'static str="review";
 const REVIEW_V1_6:bool=true;
 fn project(&self)->Option<&ProjectId>{Some(&self.project_id)}
 fn check(&self,$r:&Self::Output)->Result<(),Kind>{
 self.project_id.check(&$r.project_id)?;
 let $q=self;
 correlate($check,Kind::StaleResult)
 }
 })*
 #[must_use]
 pub fn schemas()->serde_json::Value {serde_json::json!({"version":"1.6","grants":["tasks.read","tasks.write","review"],"methods":{$($method:schema::<$request>()),*}})}
 };
}
macro_rules! same {
    ($q:ident,$r:ident) => {
        $q.task_id == $r.task_id
            && $q.run == $r.run
            && snapshot(&$q.snapshot_id)
            && $q.snapshot_id == $r.snapshot_id
    };
}
impl Rework {
    /// Check `operations.get` after rebinding with the current `project_id`.
    pub fn verify_receipt(&self, r: &Receipt) -> Result<(), Kind> {
        self.project_id.check(&r.project_id)?;
        r.verify(&self.operation_id, Some(&self.task_id), None)?;
        let run = r.active.as_ref().and_then(|a| a.run).ok_or(Kind::StaleRun)?;
        correlate(self.run.get().checked_add(1) == Some(run.get()), Kind::StaleRun)?;
        correlate(
            self.expected_revision.0.checked_add(1) == Some(r.task.revision.0),
            Kind::StaleRevision,
        )
    }
}
calls! {
 Get=>Summary,"results.get",|q,r| q.task_id==r.task_id && q.run==r.run && snapshot(&r.snapshot_id) && r.attempt.run==q.run && r.attempt.task_id==q.task_id && r.history.iter().all(|a| a.task_id==q.task_id);
 Diff=>Patch,"results.diff",|q,r|same!(q,r) && q.scope==r.scope;
 Checks=>Report,"results.checks",|q,r|same!(q,r);
 File=>Chunk,"results.file",|q,r|same!(q,r) && chunks(q,r);
 Preview=>Plan,"review.preview",|q,r|same!(q,r) && q.expected_revision.0==r.expected_revision.0 && q.rules_revision.0==r.rules_revision.0 && q.comments==r.comments && !r.prompt.is_empty() && !r.preview_id.is_empty();
 Rework=>Receipt,"tasks.rework",|q,r|q.verify_receipt(r).is_ok();
 Accept=>Receipt,"tasks.accept",|q,r|r.verify(&q.operation_id,Some(&q.task_id),None).is_ok() && r.active.is_none() && r.task.status==super::TaskStatus::Accepted;
}
