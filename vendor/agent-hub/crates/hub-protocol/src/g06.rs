//! Optional IPC 1.7 operations. A preview is never a mutation.
use super::{
    Counter, Kind, Method, OperationId, ProjectId, Receipt, Response, TaskOptions, context::Source,
    schema,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCENARIOS: [&str; 7] =
    ["tests", "review", "architecture", "dependencies", "performance", "documentation", "ci"];
macro_rules! record {
 ($name:ident {$($field:ident:$ty:ty),*}) => {
 #[derive(Clone,Debug,Serialize,Deserialize,JsonSchema)]
 pub struct $name {$(pub $field:$ty),*}
 };
}
record!(Execution {mode:Option<String>,effort:Option<String>,agent:String,cli:String,model:Option<String>,policy:String,approval:String,network:bool,checks:Vec<String>,workspace:String,source_writable:bool});
record!(Template {template_id:String,title:String,backend:String,options:TaskOptions,instruction:String,git_mode:String,verification:bool,reviewer:Option<String>});
record!(Version {template_id:String,revision:Counter,template:Option<Template>,builtin:bool});
record!(List { project_id: ProjectId });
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
record!(TemplateReceipt { project_id: ProjectId, operation_id: OperationId });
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
                Ok(Self { preview, preview_id: plan.preview_id.clone(), operation_id })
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
        && options.model.as_ref().is_none_or(|m| Some(m) == e.model.as_ref())
}
fn unique(items: &[Version]) -> bool {
    let mut ids = std::collections::BTreeSet::new();
    items.iter().all(|v| ids.insert(&v.template_id))
}
methods! {
 List=>Catalog,"templates.list","templates",|q,r|q.project_id,unique(&r.items) && r.items.iter().all(|v|!v.template_id.is_empty() && v.template.as_ref().is_none_or(|t|t.template_id==v.template_id));
 Save=>Change,"templates.save","templates",|q,r|q.project_id,q.operation_id==r.operation_id && !r.deleted && q.template.template_id==r.template_id && q.expected_revision.0.checked_add(1)==Some(r.revision.0);
 Delete=>Change,"templates.delete","templates",|q,r|q.project_id,q.operation_id==r.operation_id && r.deleted && q.template_id==r.template_id && q.expected_revision.0.checked_add(1)==Some(r.revision.0);
 TemplatePreview=>TemplatePlan,"templates.preview","templates",|q,r|q.project_id,same(&q.template,&r.template) && r.revision.0==q.expected_revision.0 && r.rules_revision.0==q.rules_revision.0 && execution(&q.template.backend,&q.template.options,&r.execution,false) && !r.prompt.is_empty();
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
