//! Optional office and repository projections for IPC 1.8.
use super::{Counter, Kind, Method, OperationId, ProjectId, Receipt, Response, RunToken, schema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
macro_rules! record {
 ($name:ident {$($field:ident:$ty:ty),*}) => {
 #[derive(Clone,Debug,Serialize,Deserialize,JsonSchema)]
 pub struct $name {$(pub $field:$ty),*}
 };
}
record!(Teams {
    project_id: ProjectId
});
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Role {
    pub role: String,
    pub backend: String,
    pub model: Option<String>,
    pub cli: Option<String>,
    pub mode: Option<String>,
    pub effort: Option<String>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub effective: Option<crate::effective::Effective>,
}
record!(Team {group:String,name:String,specialty:String,available:bool,reason:Option<String>,roles:Vec<Role>});
record!(Office {project_id:ProjectId,enabled:bool,teams:Vec<Team>,allowed_actions:Vec<String>});
record!(PlanQuery {
    project_id: ProjectId,
    task_id: String
});
record!(Step {title:String,instruction:String,expected_result:String,repository_id:Option<String>,group:String,depends_on:Vec<usize>});
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Progress {
    #[serde(flatten)]
    pub step: Step,
    pub index: usize,
    pub backend: Option<String>,
    pub state: String,
    pub result: Option<String>,
}
record!(Transfer {target:String,steps:Option<Vec<usize>>});
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Plan {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub teams: Vec<Team>,
    pub project_id: ProjectId,
    pub task_id: String,
    pub revision: Counter,
    pub rules_revision: Counter,
    pub run_token: Option<RunToken>,
    pub group: Option<String>,
    pub stage: String,
    pub steps: Vec<Progress>,
    pub next_step: Option<usize>,
    pub transfer: Option<Transfer>,
    pub wait_reason: Option<String>,
    pub result: Option<String>,
    pub allowed_actions: Vec<String>,
    pub dispatch: Option<String>,
    pub dispatches: Vec<String>,
    #[serde(default)]
    pub resume_steps: Vec<usize>,
}
record!(TeamPreview {project_id:ProjectId,task_id:String,expected_revision:Counter,rules_revision:Counter,action:String,group:String,dispatch:String,steps:Vec<Step>,step:Option<usize>,run_token:Option<RunToken>,transfer:Option<Transfer>});
record!(Repositories {project_id:ProjectId,task_id:Option<String>});
record!(Change {
    task_id: String,
    backend: String,
    path: String,
    source: String,
    observed_at: Counter
});
record!(Check {
    command: String,
    passed: bool
});
record!(Repository {repository_id:String,root:String,worktree:Option<String>,branch:Option<String>,base_sha:Option<String>,read_only:bool,complete:bool,checks:Vec<Check>,changes:Vec<Change>});
record!(Catalog {project_id:ProjectId,observed_at_ms:Option<Counter>,task_id:Option<String>,revision:Option<Counter>,rules_revision:Counter,mode:Option<String>,repositories:Vec<Repository>,allowed_actions:Vec<String>});
record!(Item {
    repository_id: String,
    read_only: bool
});
record!(RepositoryPreview {project_id:ProjectId,task_id:String,expected_revision:Counter,rules_revision:Counter,mode:String,items:Vec<Item>});
record!(Preview {project_id:ProjectId,task_id:String,revision:Counter,rules_revision:Counter,preview_id:String,action:String,prompt:String,teams:Vec<Team>,steps:Vec<Step>,repositories:Vec<Repository>,checks:Vec<String>,limitations:Vec<String>,allowed_actions:Vec<String>});
record!(Open {
    project_id: ProjectId,
    target: String
});
record!(Opened {
    project_id: ProjectId,
    target: String,
    opened: bool
});
impl Response for Opened {}
impl Response for Office {}
impl Response for Plan {}
impl Response for Preview {}
impl Response for Catalog {}

macro_rules! confirm {
    ($name:ident,$ty:ident) => {
        #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
        pub struct $name {
            #[serde(flatten)]
            pub preview: $ty,
            pub preview_id: String,
            pub operation_id: OperationId,
        }
        impl $name {
            pub fn new(
                preview: $ty,
                plan: &Preview,
                operation_id: OperationId,
            ) -> Result<Self, Kind> {
                preview.check(plan)?;
                if plan.action != Self::NAME {
                    return Err(Kind::Unsupported);
                }
                Ok(Self {
                    preview,
                    preview_id: plan.preview_id.clone(),
                    operation_id,
                })
            }
            fn verify(&self, r: &Receipt) -> Result<(), Kind> {
                r.verify(&self.operation_id, Some(&self.preview.task_id), None)?;
                if r.task.archived
                    || r.task.revision.0 < self.preview.expected_revision.0
                    || matches!(Self::NAME, "teams.start" | "teams.resume") != r.active.is_some()
                {
                    return Err(Kind::StaleResult);
                }
                Ok(())
            }
        }
    };
}
confirm!(Start, TeamPreview);
confirm!(Resume, TeamPreview);
confirm!(Handoff, TeamPreview);
confirm!(SetRepositories, RepositoryPreview);
fn valid(plan: &Preview, task: &str, action: &str, revision: Counter, rules: Counter) -> bool {
    plan.task_id == task
        && plan.action == action
        && plan.allowed_actions == [action]
        && unique_repos(&plan.repositories)
        && !plan.preview_id.is_empty()
        && plan.revision.0 == revision.0
        && plan.rules_revision.0 == rules.0
}
fn unique_repos(repos: &[Repository]) -> bool {
    let mut ids = std::collections::BTreeSet::new();
    repos
        .iter()
        .all(|v| !v.repository_id.is_empty() && ids.insert(&v.repository_id))
}
fn valid_transfer(t: &Transfer, count: usize) -> bool {
    matches!(t.target.as_str(), "north" | "south" | "lobby")
        && t.steps.as_ref().is_none_or(|steps| {
            let mut seen = std::collections::BTreeSet::new();
            !steps.is_empty() && steps.iter().all(|&i| i < count && seen.insert(i))
        })
}
impl Plan {
    fn valid_points(&self) -> bool {
        if self.resume_steps.is_empty() {
            return true;
        }
        let Some(next) = self.next_step else {
            return false;
        };
        self.run_token.is_none()
            && self.allowed_actions.iter().any(|a| a == "teams.resume")
            && self.resume_steps.first() == Some(&next)
            && self
                .steps
                .iter()
                .take_while(|s| s.state == "completed")
                .count()
                == next
            && self
                .resume_steps
                .windows(2)
                .all(|pair| matches!(pair,[a,b] if a>b))
    }
    /// The caller must display a repeat warning for an earlier point.
    pub fn resume_preview(&self, step: usize) -> Result<TeamPreview, Kind> {
        if !self.valid_points() || !self.resume_steps.contains(&step) {
            return Err(Kind::StaleResult);
        }
        let dispatch = self
            .dispatch
            .as_deref()
            .filter(|v| matches!(*v, "manual" | "sequential" | "parallel"))
            .ok_or(Kind::Unsupported)?;
        Ok(TeamPreview {
            project_id: self.project_id.clone(),
            task_id: self.task_id.clone(),
            expected_revision: self.revision,
            rules_revision: self.rules_revision,
            action: "teams.resume".into(),
            group: self.group.clone().ok_or(Kind::StaleResult)?,
            dispatch: dispatch.into(),
            steps: vec![],
            step: Some(step),
            run_token: None,
            transfer: None,
        })
    }

    /// Build a live transfer or cancellation without guessing the active dispatch.
    pub fn handoff_preview(&self, transfer: Option<Transfer>) -> Result<TeamPreview, Kind> {
        if !self.allowed_actions.iter().any(|a| a == "teams.handoff") {
            return Err(Kind::AccessDenied);
        }
        let dispatch = self
            .dispatch
            .as_deref()
            .filter(|d| matches!(*d, "manual" | "sequential" | "parallel"))
            .ok_or(Kind::Unsupported)?;
        if let Some(t) = &transfer
            && (!valid_transfer(t, self.steps.len())
                || t.steps.as_ref().is_some_and(|indices| {
                    indices.iter().any(|&i| {
                        self.steps
                            .get(i)
                            .is_none_or(|step| step.index != i || step.state != "pending")
                    })
                }))
        {
            return Err(Kind::StaleResult);
        }
        Ok(TeamPreview {
            project_id: self.project_id.clone(),
            task_id: self.task_id.clone(),
            expected_revision: self.revision,
            rules_revision: self.rules_revision,
            action: "teams.handoff".into(),
            group: self.group.clone().ok_or(Kind::StaleRun)?,
            dispatch: dispatch.to_owned(),
            steps: vec![],
            step: None,
            run_token: Some(self.run_token.clone().ok_or(Kind::StaleRun)?),
            transfer,
        })
    }
}
fn team_plan(q: &TeamPreview, r: &Preview) -> bool {
    let mut groups = std::collections::BTreeSet::new();
    let mut routed = std::collections::BTreeSet::new();
    let mut floors = std::collections::BTreeSet::new();
    r.teams.len() == 3
        && r.teams.iter().all(|t| {
            matches!(t.group.as_str(), "north" | "south" | "lobby") && groups.insert(&t.group)
        })
        && r.teams
            .first()
            .is_some_and(|t| t.group == q.group && t.available)
        && match q.action.as_str() {
            "teams.start" => {
                serde_json::to_value(&q.steps).ok() == serde_json::to_value(&r.steps).ok()
                    && (q.steps.is_empty()
                        || (q.dispatch == "parallel"
                            && q.steps.len() == 2
                            && q.steps.iter().all(|s| {
                                s.depends_on.is_empty()
                                    && floors.insert(&s.group)
                                    && s.repository_id.as_ref().is_some_and(|id| routed.insert(id))
                            })))
            }
            "teams.resume" => {
                q.steps.is_empty()
                    && q.run_token.is_none()
                    && q.transfer.is_none()
                    && q.step.is_some_and(|i| i <= r.steps.len())
            }
            "teams.handoff" => {
                q.steps.is_empty()
                    && q.run_token.is_some()
                    && q.transfer.as_ref().is_none_or(|t| {
                        r.teams.iter().any(|g| g.available && g.group == t.target)
                            && valid_transfer(t, r.steps.len())
                    })
            }
            _ => false,
        }
        && r.steps.iter().enumerate().all(|(i, s)| {
            s.depends_on.iter().all(|d| *d < i)
                && r.teams.iter().any(|t| t.group == s.group && t.available)
                && s.repository_id.as_ref().is_none_or(|id| {
                    r.repositories
                        .iter()
                        .any(|v| v.repository_id == *id && !v.read_only)
                })
        })
}
fn catalog(q: &Repositories, r: &Catalog) -> bool {
    let mut ids = std::collections::BTreeSet::new();
    q.task_id == r.task_id
        && q.task_id.is_some() == r.revision.is_some()
        && r.repositories.iter().all(|repo| {
            !repo.repository_id.is_empty()
                && ids.insert(&repo.repository_id)
                && (!repo.read_only || repo.branch.is_none())
                && repo.changes.iter().all(|c| {
                    Some(&c.task_id) == q.task_id.as_ref()
                        && c.source == "git"
                        && !c.path.is_empty()
                        && c.path.split('/').all(|s| !matches!(s, "" | "." | ".."))
                })
        })
}
macro_rules! methods {
 ($($request:ident=>$reply:ident,$method:literal,$cap:literal,|$q:ident,$r:ident|$project:expr,$check:expr;)*)=>{
 $(impl Method for $request {
 type Output=$reply;
 const NAME:&'static str=$method;
 const CAPABILITY:&'static str=$cap;
 fn project(&self)->Option<&ProjectId>{let $q=self;Some(&$project)}
 fn check(&self,$r:&Self::Output)->Result<(),Kind>{
 let $q=self;
 $project.check(&$r.project_id)?;
 if $check {Ok(())}else{Err(Kind::StaleResult)}
 }
 })*
 #[must_use]
 pub fn schemas()->serde_json::Value {serde_json::json!({"version":"1.8","methods":{$($method:schema::<$request>()),*}})}
 };
}
methods! {
 Teams=>Office,"teams.list","teams",|q,r|q.project_id,r.teams.iter().all(|t|!t.group.is_empty());
 PlanQuery=>Plan,"teams.plan","teams",|q,r|q.project_id,q.task_id==r.task_id && r.valid_points() && r.transfer.as_ref().is_none_or(|t|valid_transfer(t,r.steps.len())) && r.steps.iter().enumerate().all(|(i,s)|s.index==i && s.step.depends_on.iter().all(|d|*d<i));
 TeamPreview=>Preview,"teams.preview","teams",|q,r|q.project_id,valid(r,&q.task_id,&q.action,q.expected_revision,q.rules_revision) && team_plan(q,r);
 Repositories=>Catalog,"repositories.list","repositories",|q,r|q.project_id,catalog(q,r);
 RepositoryPreview=>Preview,"repositories.preview","repositories",|q,r|q.project_id,valid(r,&q.task_id,"tasks.set_repositories",q.expected_revision,q.rules_revision) && r.repositories.len()==q.items.len() && q.items.iter().zip(&r.repositories).all(|(i,v)|i.repository_id==v.repository_id && i.read_only==v.read_only);
 Open=>Opened,"desktop.open","teams",|q,r|q.project_id,q.target=="office" && r.target==q.target && r.opened;
Start=>Receipt,"teams.start","teams",|q,r|q.preview.project_id,{q.verify(r)?;true};
Resume=>Receipt,"teams.resume","teams",|q,r|q.preview.project_id,{q.verify(r)?;true};
Handoff=>Receipt,"teams.handoff","teams",|q,r|q.preview.project_id,{q.verify(r)?;true};
SetRepositories=>Receipt,"tasks.set_repositories","repositories",|q,r|q.preview.project_id,{q.verify(r)?;true};
}
