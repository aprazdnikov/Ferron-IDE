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
record!(Get {
    project_id: ProjectId,
    task_id: String,
    run: NonZeroU32
});
record!(Artifact {
    id: String,
    path: String,
    size: u32,
    sha256: String,
    kind: String
});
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
record!(RootIdentity {
    device: Counter,
    inode: Counter,
    birth_ns: Counter
});
record!(Checkout {
    project_root: String,
    worktree: String,
    branch: String,
    base_sha: String,
    head_sha: String
});
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Summary {
    pub project_id: ProjectId,
    pub task_id: String,
    pub run: NonZeroU32,
    pub snapshot_id: String,
    // Optional IPC 1.9 extension outside the frozen v1 schema.
    #[schemars(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<Checkout>,
    pub root_identity: Option<RootIdentity>,
    pub attempt: Attempt,
    pub history: Vec<Attempt>,
    pub summary: String,
    pub revision: Counter,
    pub rules_revision: Counter,
    pub base: String,
    pub mode: String,
    pub repository_id: Option<String>,
    pub actual_root: Option<String>,
    pub branch: Option<String>,
    pub sha: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub run_delta: State,
    pub all_changes: State,
    pub files: Vec<Change>,
    pub attachments: Vec<Artifact>,
    pub allowed_actions: Vec<String>,
}
scoped!(Diff { scope: Scope });
scoped!(Patch {scope:Scope,state:State,text:String,files:Vec<Change>});
scoped!(Checks {});
scoped!(Report {checks:Vec<Check>,review:String});
scoped!(File {
    artifact_id: String,
    offset: u32,
    limit: NonZeroU32
});
scoped!(Chunk {
    artifact_id: String,
    offset: u32,
    total: u32,
    hex: String
});
scoped!(Preview {expected_revision:Counter,rules_revision:Counter,comments:Vec<Comment>});
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Execution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    // Published schemas are immutable. IPC 1.9 extensions have a separate schema.
    #[schemars(skip)]
    pub effective: Option<crate::effective::Effective>,
    pub agent: String,
    pub cli: String,
    pub model: Option<String>,
    pub policy: String,
    pub approval: String,
    pub network: bool,
    pub checks: Vec<String>,
}

scoped!(Plan {execution:Option<Execution>,expected_revision:Counter,rules_revision:Counter,comments:Vec<Comment>,preview_id:String,prompt:String,allowed_actions:Vec<String>});
scoped!(Rework {expected_revision:Counter,rules_revision:Counter,comments:Vec<Comment>,preview_id:String,operation_id:OperationId});
scoped!(Accept {
    expected_revision: Counter,
    rules_revision: Counter,
    operation_id: OperationId
});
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
        let run = r
            .active
            .as_ref()
            .and_then(|a| a.run)
            .ok_or(Kind::StaleRun)?;
        correlate(
            self.run.get().checked_add(1) == Some(run.get()),
            Kind::StaleRun,
        )?;
        correlate(
            self.expected_revision.0.checked_add(1) == Some(r.task.revision.0),
            Kind::StaleRevision,
        )
    }
}
calls! {
 Get=>Summary,"results.get",|q,r| q.task_id==r.task_id && q.run==r.run && snapshot(&r.snapshot_id) && r.attempt.run==q.run && r.attempt.task_id==q.task_id && r.history.iter().all(|a| a.task_id==q.task_id) && r.checkout.as_ref().is_none_or(|c| c.matches(r));
 Diff=>Patch,"results.diff",|q,r|same!(q,r) && q.scope==r.scope;
 Checks=>Report,"results.checks",|q,r|same!(q,r);
 File=>Chunk,"results.file",|q,r|same!(q,r) && chunks(q,r);
 Preview=>Plan,"review.preview",|q,r|same!(q,r) && q.expected_revision.0==r.expected_revision.0 && q.rules_revision.0==r.rules_revision.0 && q.comments==r.comments && !r.prompt.is_empty() && !r.preview_id.is_empty();
 Rework=>Receipt,"tasks.rework",|q,r|q.verify_receipt(r).is_ok();
 Accept=>Receipt,"tasks.accept",|q,r|r.verify(&q.operation_id,Some(&q.task_id),None).is_ok() && r.active.is_none() && r.task.status==super::TaskStatus::Accepted;
}

impl Checkout {
    fn matches(&self, summary: &Summary) -> bool {
        summary.root_identity.is_some()
            && summary
                .repository_id
                .as_ref()
                .is_some_and(|id| !id.is_empty())
            && [&self.project_root, &self.worktree]
                .iter()
                .all(|p| checkout_path(p))
            && !self.branch.trim().is_empty()
            && summary.actual_root.as_ref() == Some(&self.worktree)
            && summary.branch.as_ref() == Some(&self.branch)
            && summary.sha.as_ref() == Some(&self.head_sha)
            && self.base_sha == self.head_sha
            && matches!(self.base_sha.len(), 40 | 64)
            && self.base_sha.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

pub(crate) fn checkout_path(p: &str) -> bool {
    if p.chars().any(char::is_control) {
        return false;
    }
    if p.starts_with('/') {
        return !p.contains("//") && !p.split('/').any(|v| matches!(v, "." | ".."));
    }
    let raw = p.strip_prefix(r"\\?\").unwrap_or(p);
    let Some((drive, tail)) = raw.split_once(":\\") else {
        return false;
    };
    drive.len() == 1
        && drive
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        && tail.split('\\').all(|c| {
            let stem = c
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            let device = matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
            ) || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| {
                    n.chars().count() == 1
                        && n.contains([
                            '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                        ])
                });
            !device
                && !c.is_empty()
                && !c.ends_with(['.', ' '])
                && !c.contains(['/', ':', '*', '?', '<', '>', '|', '"'])
        })
}

#[test]
fn checkout_requires_physical_local_path_syntax() {
    for valid in [r"C:\project", r"\\?\D:\group\repo", "/Users/test/project"] {
        assert!(checkout_path(valid));
    }
    for invalid in [
        r"C:\nul.txt",
        r"D:\COM1\tool.exe",
        r"C:\Lpt².exe",
        r"C:\aux .exe",
        r"\\server\share",
        r"C:\..\project",
        r"C:repo",
        r"C:\repo:stream",
        r"C:\dir.\repo",
        r"\\?\UNC\server\share",
    ] {
        assert!(!checkout_path(invalid));
    }
}

impl Artifact {
    /// Validate a snapshot version including the path and side in its identifier.
    pub fn verify_snapshot(&self, bytes: &[u8]) -> Result<(), Kind> {
        use sha2::{Digest, Sha256};
        let hex = |hash: &[u8]| {
            use std::fmt::Write;
            hash.iter()
                .try_fold(String::with_capacity(64), |mut out, b| {
                    write!(out, "{b:02x}").map_err(|_| Kind::Unavailable)?;
                    Ok::<_, Kind>(out)
                })
        };
        let identity = Sha256::new()
            .chain_update(self.kind.as_bytes())
            .chain_update([0])
            .chain_update(self.path.as_bytes())
            .chain_update([0])
            .chain_update(bytes)
            .finalize();
        correlate(
            matches!(self.kind.as_str(), "old" | "new")
                && !self.path.is_empty()
                && !self.path.contains('\0')
                && bytes.len() == self.size as usize
                && self.size <= 98304
                && self.sha256 == hex(&Sha256::digest(bytes))?
                && self.id == hex(&identity)?,
            Kind::StaleResult,
        )
    }
}

impl Chunk {
    /// Return a complete bounded range only after correlation with the request.
    pub fn bytes_for(&self, request: &File, size: u32) -> Result<Vec<u8>, Kind> {
        request.check(self)?;
        correlate(self.total == size, Kind::StaleResult)?;
        (0..self.hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&self.hex[i..i + 2], 16).map_err(|_| Kind::StaleResult))
            .collect()
    }
}

#[test]
fn snapshot_ranges_require_exact_metadata_and_bytes() -> Result<(), Kind> {
    let mut a = Artifact {
        kind: "new".into(),
        path: "x".into(),
        size: 3,
        sha256: super::context::text_hash("abc"),
        id: super::context::text_hash("new\0x\0abc"),
    };
    a.verify_snapshot(b"abc")?;
    let empty = Artifact {
        kind: "old".into(),
        path: "x".into(),
        size: 0,
        sha256: super::context::text_hash(""),
        id: super::context::text_hash("old\0x\0"),
    };
    empty.verify_snapshot(b"")?;
    assert!(empty.verify_snapshot(b"x").is_err());
    assert!(a.verify_snapshot(b"abd").is_err());
    a.kind = "output".into();
    assert!(a.verify_snapshot(b"abc").is_err());
    let q = File {
        project_id: ProjectId("p".into()),
        task_id: "1".into(),
        run: NonZeroU32::MIN,
        snapshot_id: "0".repeat(64),
        artifact_id: a.id.clone(),
        offset: 1,
        limit: NonZeroU32::new(2).ok_or(Kind::Unsupported)?,
    };
    let mut r = Chunk {
        project_id: q.project_id.clone(),
        task_id: q.task_id.clone(),
        run: q.run,
        snapshot_id: q.snapshot_id.clone(),
        artifact_id: q.artifact_id.clone(),
        offset: 1,
        total: 3,
        hex: "6263".into(),
    };
    assert_eq!(r.bytes_for(&q, 3)?, b"bc");
    assert!(r.bytes_for(&q, 4).is_err());
    r.offset = 0;
    assert!(r.bytes_for(&q, 3).is_err());
    r.offset = 1;
    r.hex = "zzzz".into();
    assert!(r.bytes_for(&q, 3).is_err());
    r.hex = "éé".into();
    assert!(r.bytes_for(&q, 3).is_err());
    r.hex = "62".into();
    assert!(r.bytes_for(&q, 3).is_err());
    Ok(())
}
