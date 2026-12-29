//! Configured follow-ups always refer to the current attempt.
use super::{Counter, Kind, Method, Plan, ProjectId, Response, text_hash};
use crate::{OperationId, Receipt, g06::Execution};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct FollowupPreview {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub rules_revision: Counter,
    pub confirm_method: String,
    pub run: u32,
    pub instructions: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct FollowupPlan {
    #[serde(flatten)]
    pub plan: Plan,
    pub execution: Execution,
    pub snapshot_sha256: String,
}
impl Response for FollowupPlan {}
impl FollowupPreview {
    pub fn validate(&self) -> Result<(), Kind> {
        if self
            .instructions
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 16384 || s.contains('\0'))
        {
            return Err(Kind::Unsupported);
        }
        let valid = match self.confirm_method.as_str() {
            "tasks.retry" => self.run > 0,
            "tasks.resume" | "messages.enqueue" => self.run > 0 && self.instructions.is_some(),
            "queue.resume" => self.instructions.is_none(),
            "messages.resume" => self.run > 0 && self.instructions.is_none(),
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(Kind::Unsupported)
        }
    }
    pub fn snapshot(&self, r: &FollowupPlan) -> Result<String, Kind> {
        let mut data = serde_json::json!(["followup.v1", self, r.plan, r.execution]);
        // v1 clients discard extensions. The owner separately binds the entire
        // selection, including approval, to the single-use preview ticket.
        data.get_mut(3)
            .and_then(serde_json::Value::as_object_mut)
            .ok_or(Kind::Unsupported)?
            .remove("effective");
        data.sort_all_objects();
        Ok(text_hash(
            &serde_json::to_string(&data).map_err(|_| Kind::Unsupported)?,
        ))
    }
}
impl Method for FollowupPreview {
    type Output = FollowupPlan;
    const NAME: &'static str = "tasks.preview";
    const CAPABILITY: &'static str = "context.followup";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &FollowupPlan) -> Result<(), Kind> {
        self.validate()?;
        let p = &r.plan;
        self.project_id.check(&p.project_id)?;
        if p.revision.map(|v| v.0) != Some(self.expected_revision.0)
            || p.rules_revision.0 != self.rules_revision.0
            || p.task_id != self.task_id
        {
            return Err(Kind::StaleRevision);
        }
        if p.last_run.map_or(0, std::num::NonZeroU32::get) != self.run {
            return Err(Kind::StaleRun);
        }
        if !p.preview_id.starts_with("followup:")
            || p.prompt.trim().is_empty()
            || p.prompt.len() > 16384
            || p.agent != r.execution.agent
            || r.execution.cli.trim().is_empty()
            || p.model != r.execution.model
            || p.policy != "configured"
            || r.execution.policy != p.policy
            || r.execution.workspace != "workspace"
            || !r.execution.source_writable
            || p.base != "workspace"
            || p.allowed_actions.as_deref() != Some(std::slice::from_ref(&self.confirm_method))
            || self.snapshot(r)? != r.snapshot_sha256
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}
macro_rules! followup {
    ($($name:ident,$method:literal,$new:ident);+ $(;)?)=>{$(
        #[derive(Clone,Debug,Serialize,Deserialize,JsonSchema)]
        pub struct $name{
            #[serde(flatten)] pub preview:FollowupPreview,
            pub operation_id:OperationId,pub preview_id:String,pub prompt_sha256:String,pub snapshot_sha256:String
        }
        impl FollowupPreview{
            pub fn $new(&self,r:&FollowupPlan,operation_id:OperationId)->Result<$name,Kind>{
                self.check(r)?;
                if self.confirm_method!=$method{return Err(Kind::Unsupported);}
                Ok($name{preview:self.clone(),operation_id,preview_id:r.plan.preview_id.clone(),prompt_sha256:text_hash(&r.plan.prompt),snapshot_sha256:r.snapshot_sha256.clone()})
            }
        }
        impl Method for $name{
            const NAME:&'static str=$method;
            const CAPABILITY:&'static str="context.followup";
            type Output=Receipt;
            fn project(&self)->Option<&ProjectId>{Some(&self.preview.project_id)}
            fn check(&self,r:&Receipt)->Result<(),Kind>{
                self.preview.project_id.check(&r.project_id)?;
                if self.preview.confirm_method!=Self::NAME{return Err(Kind::Unsupported);}
                r.verify(&self.operation_id,Some(&self.preview.task_id),None)
            }
        }
    )+}
}
followup!(ConfirmRetry,"tasks.retry",retry; ConfirmResume,"tasks.resume",resume;ConfirmQueueResume,"queue.resume",queue_resume;ConfirmMessage,"messages.enqueue",message;ConfirmMessagesResume,"messages.resume",messages_resume);

#[must_use]
pub fn extension_schemas() -> serde_json::Value {
    use crate::schema;
    serde_json::json!({"version":"1.9","grants":["tasks.read","tasks.write"],"methods":{
        "tasks.preview":{"context.profile":schema::<super::ProfilePreview>(),"context.followup":schema::<FollowupPreview>()},
        "tasks.retry":schema::<ConfirmRetry>(),
        "tasks.resume":schema::<ConfirmResume>(),
        "queue.resume":schema::<ConfirmQueueResume>(),
        "messages.enqueue":schema::<ConfirmMessage>(),
        "messages.resume":schema::<ConfirmMessagesResume>()
    }})
}
