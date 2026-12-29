//! Optional IPC 1.7 operations. A preview is never a mutation.
use super::{
    Counter, Kind, Method, OperationId, ProjectId, Receipt, Response, TaskOptions, context::Source,
    schema,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCENARIOS: [&str; 7] = [
    "tests",
    "review",
    "architecture",
    "dependencies",
    "performance",
    "documentation",
    "ci",
];
macro_rules! record {
 ($name:ident {$($field:ident:$ty:ty),*}) => {
 #[derive(Clone,Debug,Serialize,Deserialize,JsonSchema)]
 pub struct $name {$(pub $field:$ty),*}
 };
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Execution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    // Published schemas are immutable. IPC 1.9 extensions have a separate schema.
    #[schemars(skip)]
    pub effective: Option<crate::effective::Effective>,
    pub mode: Option<String>,
    pub effort: Option<String>,
    pub agent: String,
    pub cli: String,
    pub model: Option<String>,
    pub policy: String,
    pub approval: String,
    pub network: bool,
    pub checks: Vec<String>,
    pub workspace: String,
    pub source_writable: bool,
}

record!(Template {template_id:String,title:String,backend:String,options:TaskOptions,instruction:String,git_mode:String,verification:bool,reviewer:Option<String>});
record!(Version {template_id:String,revision:Counter,template:Option<Template>,builtin:bool});
record!(List {
    project_id: ProjectId
});
record!(Catalog {project_id:ProjectId,items:Vec<Version>});
record!(Save {
    project_id: ProjectId,
    operation_id: OperationId,
    expected_revision: Counter,
    rules_revision: Counter,
    template: Template
});
record!(Delete {
    project_id: ProjectId,
    operation_id: OperationId,
    expected_revision: Counter,
    template_id: String
});
record!(TemplateReceipt {
    project_id: ProjectId,
    operation_id: OperationId
});
record!(Change {
    project_id: ProjectId,
    operation_id: OperationId,
    template_id: String,
    revision: Counter,
    deleted: bool
});
record!(TemplatePreview {
    project_id: ProjectId,
    expected_revision: Counter,
    rules_revision: Counter,
    template: Template
});
record!(TemplatePlan {
    project_id: ProjectId,
    revision: Counter,
    rules_revision: Counter,
    template: Template,
    prompt: String,
    execution: Execution
});
record!(Preview {project_id:ProjectId,task_id:String,expected_revision:Counter,rules_revision:Counter,action:String,backend:String,options:TaskOptions,summary:String,runs:Vec<u32>,sources:Vec<Source>});
record!(Plan {project_id:ProjectId,task_id:String,revision:Counter,rules_revision:Counter,preview_id:String,prompt:String,execution:Execution,limitations:Vec<String>,allowed_actions:Vec<String>});
macro_rules! confirm {
    ($name:ident) => {
        #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
        pub struct $name {
            #[serde(flatten)]
            pub preview: Preview,
            pub preview_id: String,
            pub operation_id: OperationId,
        }
        impl $name {
            pub fn new(
                preview: Preview,
                plan: &Plan,
                operation_id: OperationId,
            ) -> Result<Self, Kind> {
                preview.check(plan)?;
                if preview.action != Self::NAME
                    || !plan.allowed_actions.contains(&preview.action)
                    || plan.preview_id.is_empty()
                {
                    return Err(Kind::Unsupported);
                }
                Ok(Self {
                    preview,
                    preview_id: plan.preview_id.clone(),
                    operation_id,
                })
            }
        }
    };
}
confirm!(Assign);
confirm!(SecondOpinion);
impl Response for Plan {}
impl Response for Catalog {}
impl Response for Change {}
impl Response for TemplatePlan {}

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
 pub fn schemas()->serde_json::Value {serde_json::json!({"version":"1.7","methods":{$($method:schema::<$request>()),*}})}
 };
}
fn same(t: &Template, u: &Template) -> bool {
    serde_json::to_value(t).ok() == serde_json::to_value(u).ok()
}
fn execution(agent: &str, options: &TaskOptions, e: &Execution, opinion: bool) -> bool {
    !agent.is_empty()
        && agent == e.agent
        && !e.cli.trim().is_empty()
        && e.policy == "configured"
        && e.approval == "provider"
        && (e.network || opinion)
        && options
            .model
            .as_ref()
            .is_none_or(|m| Some(m) == e.model.as_ref())
}
fn template_execution(t: &Template, e: &Execution) -> bool {
    let isolated = t.git_mode == "isolated";
    e.workspace == t.git_mode
        && e.source_writable != isolated
        && execution(&t.backend, &t.options, e, isolated && e.effective.is_some())
        && e.effective.as_ref().is_none_or(|policy| {
            e.network != isolated
                && policy.network == e.network
                && policy.source_writable == e.source_writable
                && policy.valid(&t.backend)
        })
}
fn unique(items: &[Version]) -> bool {
    let mut ids = std::collections::BTreeSet::new();
    items.iter().all(|v| ids.insert(&v.template_id))
}
methods! {
 List=>Catalog,"templates.list","templates",|q,r|q.project_id,unique(&r.items) && r.items.iter().all(|v|!v.template_id.is_empty() && v.template.as_ref().is_none_or(|t|t.template_id==v.template_id));
 Save=>Change,"templates.save","templates",|q,r|q.project_id,q.operation_id==r.operation_id && !r.deleted && q.template.template_id==r.template_id && q.expected_revision.0.checked_add(1)==Some(r.revision.0);
 Delete=>Change,"templates.delete","templates",|q,r|q.project_id,q.operation_id==r.operation_id && r.deleted && q.template_id==r.template_id && q.expected_revision.0.checked_add(1)==Some(r.revision.0);
 TemplatePreview=>TemplatePlan,"templates.preview","templates",|q,r|q.project_id,same(&q.template,&r.template) && r.revision.0==q.expected_revision.0 && r.rules_revision.0==q.rules_revision.0 && template_execution(&q.template,&r.execution) && !r.prompt.is_empty();
 Preview=>Plan,"handoff.preview","handoff",|q,r|q.project_id,q.task_id==r.task_id && q.expected_revision.0==r.revision.0 && q.rules_revision.0==r.rules_revision.0 && execution(&q.backend,&q.options,&r.execution,q.action=="tasks.second_opinion") && match q.action.as_str(){"tasks.assign"=>matches!((r.execution.workspace.as_str(),r.execution.source_writable),("workspace"|"shared",true)|("isolated",false)),"tasks.second_opinion"=>r.execution.workspace=="temporary" && !r.execution.source_writable && r.execution.checks.is_empty(),_=>false} && !r.prompt.is_empty() && r.allowed_actions.iter().all(|a|*a==q.action);
 Assign=>Receipt,"tasks.assign","handoff",|q,r|q.preview.project_id,q.preview.action==Self::NAME && q.operation_id==r.operation_id && r.task.task_id==q.preview.task_id && q.preview.expected_revision.0.checked_add(1)==Some(r.task.revision.0) && !r.task.archived && r.active.is_none();
 SecondOpinion=>Receipt,"tasks.second_opinion","handoff",|q,r|q.preview.project_id,q.preview.action==Self::NAME && q.operation_id==r.operation_id && !r.task.task_id.is_empty() && r.task.task_id!=q.preview.task_id && r.task.opinion_of.as_ref()==Some(&q.preview.task_id) && !r.task.archived && matches!(r.task.status,crate::TaskStatus::Planned) && r.task.revision.0==1 && r.active.is_none();
}

impl Method for TemplateReceipt {
    type Output = Change;
    const NAME: &'static str = "templates.receipt";
    const CAPABILITY: &'static str = "templates";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &Change) -> Result<(), Kind> {
        self.project_id.check(&r.project_id)?;
        // Save and Delete accept every UUID, including nil in existing books.
        if self.operation_id != r.operation_id || r.template_id.is_empty() || r.revision.0 == 0 {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}

/// Optional IPC 1.9. Creating an opinion card does not authorize running it.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpinionPreview {
    pub project_id: ProjectId,
    pub task_id: String,
    pub opinion_of: String,
    pub expected_revision: Counter,
    pub rules_revision: Counter,
}

record!(OpinionPlan {
    project_id: ProjectId,
    task_id: String,
    opinion_of: String,
    backend: String,
    prompt_sha256: String,
    revision: Counter,
    rules_revision: Counter,
    preview_id: String,
    prompt: String,
    execution: Execution,
    limitations: Vec<String>,
    allowed_actions: Vec<String>
});
impl Response for OpinionPlan {}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpinionStart {
    #[serde(flatten)]
    pub preview: OpinionPreview,
    pub preview_id: String,
    pub operation_id: OperationId,
}

impl OpinionStart {
    pub fn new(
        preview: OpinionPreview,
        plan: &OpinionPlan,
        operation_id: OperationId,
    ) -> Result<Self, Kind> {
        preview.check(plan)?;
        Ok(Self {
            preview,
            preview_id: plan.preview_id.clone(),
            operation_id,
        })
    }
}

impl Method for OpinionPreview {
    type Output = OpinionPlan;
    const NAME: &'static str = "opinion.preview";
    const CAPABILITY: &'static str = "execution.second_opinion";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &OpinionPlan) -> Result<(), Kind> {
        self.project_id.check(&r.project_id)?;
        let task_id = |id: &str| {
            id.parse::<u64>()
                .is_ok_and(|v| v > 0 && v.to_string() == id)
        };
        let e = &r.execution;
        if r.task_id != self.task_id
            || r.opinion_of != self.opinion_of
            || r.task_id == r.opinion_of
            || !task_id(&r.task_id)
            || !task_id(&r.opinion_of)
            || r.revision.0 != self.expected_revision.0
            || r.rules_revision.0 != self.rules_revision.0
            || r.allowed_actions != [OpinionStart::NAME]
            || r.prompt.trim().is_empty()
            || r.limitations.is_empty()
            || r.limitations.iter().any(|s| s.trim().is_empty())
            || r.preview_id
                .strip_prefix("opinion.preview:")
                .is_none_or(|s| uuid::Uuid::parse_str(s).is_err())
            || r.backend != e.agent
            || r.prompt_sha256 != crate::context::text_hash(&r.prompt)
            || e.agent.trim().is_empty()
            || !super::review::checkout_path(&e.cli)
            || e.cli.len() < 2
            || e.policy != "configured"
            || e.approval != "provider"
            || e.workspace != "temporary"
            || e.network
            || e.source_writable
            || !e.checks.is_empty()
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}
impl Method for OpinionStart {
    type Output = Receipt;
    const NAME: &'static str = "opinion.start";
    const CAPABILITY: &'static str = OpinionPreview::CAPABILITY;
    fn project(&self) -> Option<&ProjectId> {
        self.preview.project()
    }
    fn check(&self, r: &Receipt) -> Result<(), Kind> {
        self.preview.project_id.check(&r.project_id)?;
        r.verify(&self.operation_id, Some(&self.preview.task_id), None)?;
        if r.task.archived
            || r.task.revision.0 <= self.preview.expected_revision.0
            || r.task.opinion_of.as_ref() != Some(&self.preview.opinion_of)
            || r.task.status == crate::TaskStatus::Unknown
            || !r.active.as_ref().is_some_and(|a| {
                a.role == "agent"
                    && a.run.is_some_and(|v| v.get() == 1)
                    && !a.run_token.0.is_empty()
            })
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}

#[must_use]
pub fn opinion_schemas() -> serde_json::Value {
    serde_json::json!({"version":"1.9","methods":{"opinion.preview":schema::<OpinionPreview>(),"opinion.start":schema::<OpinionStart>()}})
}

#[test]
fn opinion_consent_binds_origin_and_forbids_source_writes_and_network()
-> Result<(), Box<dyn std::error::Error>> {
    let q = OpinionPreview {
        project_id: ProjectId("p".into()),
        task_id: "2".into(),
        opinion_of: "1".into(),
        expected_revision: Counter(1),
        rules_revision: Counter(0),
    };
    let p: OpinionPlan = serde_json::from_value(
        serde_json::json!({"project_id":"p","task_id":"2","opinion_of":"1","revision":"1","rules_revision":"0","preview_id":"opinion.preview:7e2bb87e-503b-4c0b-ae28-4c208ad691b5","prompt":"text","backend":"codex","prompt_sha256":crate::context::text_hash("text"),"execution":{"agent":"codex","cli":"/cli","policy":"configured","approval":"provider","network":false,"checks":[],"workspace":"temporary","source_writable":false},"limitations":["offline"],"allowed_actions":["opinion.start"]}),
    )?;
    assert_eq!(q.check(&p), Ok(()));
    let op = OperationId(uuid::Uuid::nil());
    let Ok(start) = OpinionStart::new(q.clone(), &p, op) else {
        return Err("valid plan rejected".into());
    };
    let mut params = serde_json::to_value(start)?;
    let _: OpinionStart = serde_json::from_value(params.clone())?;
    params["text"] = "other".into();
    assert!(serde_json::from_value::<OpinionStart>(params).is_err());
    let mut changed = p.clone();
    for invalid in ["relative.exe", r"C:\nul.exe", r"\\?\C:\con\cli.exe"] {
        changed.execution.cli = invalid.into();
        assert!(q.check(&changed).is_err());
    }
    changed = p.clone();
    changed.execution.network = true;
    assert!(q.check(&changed).is_err());
    changed = p.clone();
    changed.execution.source_writable = true;
    assert!(q.check(&changed).is_err());
    changed = p.clone();
    changed.opinion_of = "3".into();
    assert!(q.check(&changed).is_err());
    changed = p;
    changed.allowed_actions.clear();
    assert!(q.check(&changed).is_err());
    Ok(())
}
