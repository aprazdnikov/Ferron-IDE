//! Experimental isolated-owner methods negotiated only in IPC 1.4.
use super::{Card, Counter, JsonSchema, Kind, Method, OperationId, ProjectId, Response};
use serde::{Deserialize, Serialize};

macro_rules! record {
    ($name:ident { $($f:ident:$t:ty),* $(,)? })=>{
        #[derive(Debug,Clone,Serialize,Deserialize,JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {$(pub $f:$t),*}
    }
}
record!(Preview {
    project_id: ProjectId,
    task_id: String,
    expected_revision: Counter,
    rules_revision: Counter,
    branch: String
});
record!(Prepare {
    project_id: ProjectId,
    task_id: String,
    expected_revision: Counter,
    rules_revision: Counter,
    branch: String,
    operation_id: OperationId,
    preview_id: String,
    expected_sha: String,
    confirmed: bool
});
record!(Status {
    project_id: ProjectId,
    operation_id: OperationId
});
record!(Lookup {
    project_id: ProjectId,
    operation_id: OperationId
});
record!(Summary{total:usize,sample:Vec<String>,partial:bool,oversized:usize});
record!(Base{remote:String,branch:String,local_sha:Option<String>,cached_sha:String});
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Shared,
    Isolated,
}
record!(Plan{project_id:ProjectId,task_id:String,expected_revision:Counter,rules_revision:Counter,branch:String,preview_id:String,repository_id:String,actual_root:String,execution_dir:String,mode:Mode,current_branch:String,head:String,base:Base,changes:Summary,tree:Summary,may_switch_shared_branch:bool,allowed_actions:Vec<String>});
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum State {
    Preparing,
    Ready,
    Failed,
    Interrupted,
}
record!(Accepted{project_id:ProjectId,operation_id:OperationId,task:Card,active:Option<super::Active>,git_state:State});
record!(Outcome{project_id:ProjectId,operation_id:OperationId,task_id:String,revision:Counter,state:State,reason:Option<String>,prepared_sha:Option<String>,fetched_sha:Option<String>});
impl Response for Plan {}
impl Response for Accepted {}
impl Response for Outcome {}
pub(super) fn sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
impl Summary {
    fn valid(&self) -> bool {
        self.sample.len().checked_add(self.oversized) == Some(self.total.min(32))
            && self.partial == (self.sample.len() < self.total)
            && self.sample.iter().all(|s| s.len() <= 512)
    }
}
impl Preview {
    pub fn confirm(&self, plan: &Plan, operation_id: OperationId) -> Result<Prepare, Kind> {
        self.check(plan)?;
        if plan.allowed_actions != ["git.prepare"] {
            return Err(Kind::Busy);
        }
        Ok(Prepare {
            project_id: self.project_id.clone(),
            operation_id,
            task_id: self.task_id.clone(),
            expected_revision: self.expected_revision,
            rules_revision: self.rules_revision,
            branch: self.branch.clone(),
            preview_id: plan.preview_id.clone(),
            expected_sha: plan.base.cached_sha.clone(),
            confirmed: true,
        })
    }
}
macro_rules! method {
    ($input:ty,$output:ty,$name:literal,$q:ident,$r:ident,$check:expr) => {
        impl Method for $input {
            type Output = $output;
            const NAME: &'static str = $name;
            const CAPABILITY: &'static str = "git.prepare";
            fn project(&self) -> Option<&ProjectId> {
                Some(&self.project_id)
            }
            fn check(&self, $r: &Self::Output) -> Result<(), Kind> {
                self.project_id.check(&$r.project_id)?;
                let $q = self;
                if $check {
                    Ok(())
                } else {
                    Err(Kind::StaleResult)
                }
            }
        }
    };
}
method!(
    Preview,
    Plan,
    "git.preview",
    q,
    r,
    q.task_id == r.task_id
        && q.branch == r.branch
        && q.expected_revision.0 == r.expected_revision.0
        && q.rules_revision.0 == r.rules_revision.0
        && !r.preview_id.is_empty()
        && super::review::checkout_path(&r.actual_root)
        && super::review::checkout_path(&r.execution_dir)
        && !r.repository_id.is_empty()
        && !r.base.remote.is_empty()
        && !r.base.branch.is_empty()
        && sha(&r.head)
        && sha(&r.base.cached_sha)
        && r.head.len() == r.base.cached_sha.len()
        && r.base
            .local_sha
            .as_ref()
            .is_none_or(|v| sha(v) && v.len() == r.head.len())
        && r.tree.valid()
        && r.changes.valid()
        && (r.allowed_actions.is_empty() || r.allowed_actions == ["git.prepare"])
        && match r.mode {
            Mode::Shared =>
                r.may_switch_shared_branch
                    && r.actual_root == r.execution_dir
                    && (r.changes.total == 0 || r.allowed_actions.is_empty()),
            Mode::Isolated =>
                !r.may_switch_shared_branch
                    && r.execution_dir
                        == if r.actual_root.starts_with('/') {
                            format!("{}/.agent-hub-worktrees/{}", r.actual_root, q.task_id)
                        } else {
                            format!(r"{}\.agent-hub-worktrees\{}", r.actual_root, q.task_id)
                        },
        }
);
fn accepted(id: &OperationId, r: &Accepted) -> bool {
    *id == r.operation_id
        && r.git_state == State::Preparing
        && r.active.is_none()
        && !r.task.archived
        && r.task.allowed_actions.is_empty()
}
method!(
    Prepare,
    Accepted,
    "git.prepare",
    q,
    r,
    accepted(&q.operation_id, r)
        && q.confirmed
        && q.task_id == r.task.task_id
        && q.expected_revision.0.checked_add(1) == Some(r.task.revision.0)
);
method!(
    Lookup,
    Accepted,
    "operations.get",
    q,
    r,
    accepted(&q.operation_id, r)
);
method!(
    Status,
    Outcome,
    "git.status",
    q,
    r,
    q.operation_id == r.operation_id
        && r.fetched_sha.as_deref().is_none_or(sha)
        && (r.state == State::Ready) == r.prepared_sha.is_some()
        && r.prepared_sha.as_deref().is_none_or(sha)
        && matches!(r.state, State::Failed | State::Interrupted) == r.reason.is_some()
);

record!(Create {
    project_id: ProjectId,
    operation_id: OperationId,
    title: String,
    prompt: String,
    git_mode: Mode,
    rules_revision: Counter
});
impl Method for Create {
    type Output = super::Receipt;
    const NAME: &'static str = "tasks.create";
    const CAPABILITY: &'static str = "git.context";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &Self::Output) -> Result<(), Kind> {
        self.project_id.check(&r.project_id)?;
        r.verify(&self.operation_id, None, None)?;
        if r.active.is_some()
            || r.task.archived
            || r.task.revision.0 != if self.git_mode == Mode::Shared { 1 } else { 2 }
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}

/// Explicit backend selection for a negotiated working-profile owner.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectedCreate {
    pub project_id: ProjectId,
    pub operation_id: OperationId,
    pub title: String,
    pub prompt: String,
    pub agent: String,
    pub options: super::TaskOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_mode: Option<Mode>,
    pub rules_revision: Counter,
}
impl SelectedCreate {
    pub fn validate(&self) -> Result<(), Kind> {
        if self.project_id.0.is_empty() || !super::context::configured(&self.agent, &self.options) {
            return Err(Kind::Unsupported);
        }
        Ok(())
    }
}
impl Method for SelectedCreate {
    type Output = super::Receipt;
    const NAME: &'static str = "tasks.create";
    const CAPABILITY: &'static str = "agents.select";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &Self::Output) -> Result<(), Kind> {
        self.validate()?;
        self.project_id.check(&r.project_id)?;
        r.verify(&self.operation_id, None, None)?;
        if r.active.is_some()
            || r.task.archived
            || r.task.task_id.is_empty()
            || r.task.status != super::TaskStatus::Planned
            || r.task.title != self.title
            || r.task.revision.0
                != 1 + u64::from(self.git_mode == Some(Mode::Isolated))
                    + u64::from(self.options.model.is_some())
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}
