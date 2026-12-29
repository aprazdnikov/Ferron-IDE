//! A connection has at most one pending request or live grant.
//! Only the built-in calls implement this private module's policy trait.
use hub_protocol::{
    Access, AccessRequest, AccessState, AccessStatus, Answer, Approve, Bind, Create, GetResult,
    Kind, Method, Preview, ProjectId, Resolve, Resolved, Revoke, Rework, Start,
};
use jiff::Timestamp;

pub struct Session {
    root: String,
    requested: Option<Vec<String>>,
    reply: Access,
    pending_until: Option<Timestamp>,
}

impl Session {
    fn grant(&self) -> Result<&ProjectId, Kind> {
        if self.reply.state != AccessState::Granted {
            return Err(Kind::AccessDenied);
        }
        self.reply
            .project_id
            .as_ref()
            .filter(|id| !id.0.is_empty())
            .ok_or(Kind::AccessDenied)
    }
    pub fn require(&self, project: &ProjectId, capability: &str) -> Result<(), Kind> {
        self.grant()?.check(project)?;
        if !self.reply.actions.iter().any(|a| a == capability) {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
    fn new(
        root: String,
        requested: Option<Vec<String>>,
        reply: &mut Access,
        now: Timestamp,
        limit: Option<Timestamp>,
    ) -> Result<Option<Self>, Kind> {
        if !matches!(reply.state, AccessState::Pending | AccessState::Granted) {
            return Ok(None);
        }
        if reply.request_id.is_empty() || root.trim().is_empty() {
            return Err(Kind::AccessDenied);
        }
        if limit.is_some_and(|end| now >= end) {
            return Err(Kind::Expired);
        }
        let pending_until = if reply.state == AccessState::Pending {
            let end = reply
                .deadline
                .as_deref()
                .ok_or(Kind::Expired)?
                .parse::<Timestamp>()
                .map_err(|_| Kind::Expired)?;
            if now >= end {
                return Err(Kind::Expired);
            }
            let effective = limit.map_or(end, |old| old.min(end));
            if effective < end {
                reply.deadline = Some(effective.to_string());
            }
            Some(effective)
        } else {
            None
        };
        let state = Self {
            root,
            requested,
            reply: reply.clone(),
            pending_until,
        };
        if reply.state == AccessState::Granted {
            if reply
                .binding_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
            {
                return Err(Kind::AccessDenied);
            }
            state.grant()?;
            if let Some(requested) = &state.requested
                && reply.actions.iter().any(|a| !requested.contains(a))
            {
                return Err(Kind::AccessDenied);
            }
        }
        Ok(Some(state))
    }
}

pub trait Call: Method {
    fn requested_actions(&self) -> &[String] {
        &[]
    }
    fn validate_selection(_response: &Self::Output) -> bool {
        true
    }
    fn selected(&self) -> bool {
        Self::CAPABILITY == "agents.select"
    }
    fn prepared(&self) -> bool {
        false
    }
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let id = self.project().ok_or(Kind::WrongProject)?;
        let grant = session.ok_or(Kind::AccessDenied)?;
        if Self::CAPABILITY == "execution.second_opinion" {
            grant.require(id, "tasks.read")?;
            grant.require(id, "tasks.write")?;
            return grant.require(id, "handoff");
        }
        if Self::NAME.starts_with("automation.") {
            grant.require(id, "tasks.read")?;
            grant.require(id, "automation.read")?;
            if matches!(Self::NAME, "automation.create_task" | "automation.stop") {
                grant.require(id, "tasks.write")?;
            }
        }
        if matches!(Self::CAPABILITY, "teams" | "repositories") {
            grant.require(id, "tasks.read")?;
            if !matches!(
                Self::NAME,
                "teams.list" | "teams.plan" | "repositories.list"
            ) {
                grant.require(id, "tasks.write")?;
                if !matches!(Self::NAME, "desktop.open" | "teams.handoff") {
                    grant.require(id, "git.prepare")?;
                }
            }
        }
        if matches!(Self::CAPABILITY, "git.prepare" | "templates" | "handoff") || Self::REVIEW_V1_6
        {
            grant.require(id, "tasks.read")?;
            grant.require(id, "tasks.write")?;
        }
        if Self::REVIEW_V1_6 && matches!(Self::NAME, "tasks.rework" | "review.preview") {
            grant.require(id, "git.prepare")?;
        }
        if matches!(
            Self::CAPABILITY,
            "context" | "context.confirm" | "context.enqueue"
        ) {
            grant.require(id, "tasks.read")?;
            grant.require(id, "tasks.write")
        } else {
            grant.require(id, Self::CAPABILITY)
        }
    }
    fn accept(
        self,
        _reply: &mut Self::Output,
        _session: &mut Option<Session>,
        _now: Timestamp,
    ) -> Result<(), Kind> {
        Ok(())
    }
}

impl Call for hub_protocol::git::Create {
    fn prepared(&self) -> bool {
        true
    }
    fn authorize(&self, _: Option<&Session>) -> Result<(), Kind> {
        Ok(())
    }
}
impl Call for Create {}
impl Call for Preview {}
impl Call for hub_protocol::context::RulesQuery {}
impl Call for hub_protocol::context::ContextPreview {
    fn selected(&self) -> bool {
        self.agent != "fixture"
    }
    fn prepared(&self) -> bool {
        self.target.base == "prepared"
    }

    fn accept(
        self,
        reply: &mut Self::Output,
        session: &mut Option<Session>,
        _: Timestamp,
    ) -> Result<(), Kind> {
        let root = &session.as_ref().ok_or(Kind::AccessDenied)?.root;
        let expected = if self.target.base == "prepared" && self.target.mode == "isolated" {
            if self.task_id.parse::<u64>().is_err() {
                return Err(Kind::WrongProject);
            }
            format!("{root}/.agent-hub-worktrees/{}", self.task_id)
        } else {
            root.clone()
        };
        if expected != reply.context.target.actual_root {
            return Err(Kind::WrongProject);
        }
        Ok(())
    }
}
impl Call for Start {}
impl Call for Approve {}
impl Call for Answer {}
impl Call for GetResult {}
impl Call for Rework {}

impl Call for hub_protocol::g06::TemplateReceipt {}
impl Call for hub_protocol::SessionRequest {
    fn requested_actions(&self) -> &[String] {
        &self.0.actions
    }
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        self.0.authorize(session)
    }
    fn accept(
        self,
        reply: &mut Access,
        session: &mut Option<Session>,
        now: Timestamp,
    ) -> Result<(), Kind> {
        self.0.accept(reply, session, now)
    }
}
impl Call for AccessRequest {
    fn requested_actions(&self) -> &[String] {
        &self.actions
    }
    fn authorize(&self, _session: Option<&Session>) -> Result<(), Kind> {
        if self.root.trim().is_empty() {
            return Err(Kind::WrongProject);
        }
        Ok(())
    }
    fn accept(
        self,
        reply: &mut Access,
        session: &mut Option<Session>,
        now: Timestamp,
    ) -> Result<(), Kind> {
        *session = Session::new(self.root, Some(self.actions), reply, now, None)?;
        Ok(())
    }
}
impl Call for Bind {
    fn authorize(&self, _session: Option<&Session>) -> Result<(), Kind> {
        if self.root.trim().is_empty() || self.binding_id.trim().is_empty() {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
    fn accept(
        self,
        reply: &mut Access,
        session: &mut Option<Session>,
        now: Timestamp,
    ) -> Result<(), Kind> {
        if matches!(reply.state, AccessState::Granted | AccessState::Pending)
            && reply.binding_id.as_ref() != Some(&self.binding_id)
        {
            return Err(Kind::AccessDenied);
        }
        *session = Session::new(self.root, None, reply, now, None)?;
        Ok(())
    }
}
impl Call for AccessStatus {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        if self.request_id != session.ok_or(Kind::AccessDenied)?.reply.request_id {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
    fn accept(
        self,
        reply: &mut Access,
        session: &mut Option<Session>,
        now: Timestamp,
    ) -> Result<(), Kind> {
        let previous = session.take().ok_or(Kind::AccessDenied)?;
        if previous.reply.state == AccessState::Granted && reply.state == AccessState::Pending {
            return Err(Kind::AccessDenied);
        }
        if previous.reply.binding_id.is_some()
            && matches!(reply.state, AccessState::Pending | AccessState::Granted)
            && previous.reply.binding_id != reply.binding_id
        {
            return Err(Kind::AccessDenied);
        }
        if previous.reply.state == AccessState::Granted && reply.state == AccessState::Granted {
            previous
                .grant()?
                .check(reply.project_id.as_ref().ok_or(Kind::AccessDenied)?)?;
        }
        *session = Session::new(
            previous.root,
            previous.requested,
            reply,
            now,
            previous.pending_until,
        )?;
        Ok(())
    }
}
impl Call for Revoke {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let old = session.ok_or(Kind::AccessDenied)?;
        old.grant()?.check(&self.project_id)?;
        if old.reply.binding_id.as_ref() != Some(&self.binding_id) {
            return Err(Kind::AccessDenied);
        }
        Ok(())
    }
}
impl Call for Resolve {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let old = session.ok_or(Kind::AccessDenied)?;
        if self.root != old.root {
            return Err(Kind::WrongProject);
        }
        old.require(old.grant()?, Self::CAPABILITY)
    }
    fn accept(
        self,
        reply: &mut Resolved,
        session: &mut Option<Session>,
        _now: Timestamp,
    ) -> Result<(), Kind> {
        session
            .as_ref()
            .ok_or(Kind::AccessDenied)?
            .grant()?
            .check(&reply.project_id)
    }
}

impl Call for hub_protocol::Agents {}
impl Call for hub_protocol::Tasks {}
impl Call for hub_protocol::GetTask {}
impl Call for hub_protocol::Queue {}
impl Call for hub_protocol::Worktrees {}
impl Call for hub_protocol::Projects {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let session = session.ok_or(Kind::AccessDenied)?;
        session.require(session.grant()?, Self::CAPABILITY)
    }
    fn accept(
        self,
        reply: &mut Self::Output,
        session: &mut Option<Session>,
        _: Timestamp,
    ) -> Result<(), Kind> {
        let id = session.as_ref().ok_or(Kind::AccessDenied)?.grant()?;
        for project in &reply.projects {
            id.check(&project.project_id)?;
        }
        Ok(())
    }
}
impl Call for hub_protocol::Health {
    fn authorize(&self, _: Option<&Session>) -> Result<(), Kind> {
        Ok(())
    }
}
impl Call for hub_protocol::Retry {}
impl Call for hub_protocol::Resume {}
impl Call for hub_protocol::OperationGet {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let session = session.ok_or(Kind::AccessDenied)?;
        session
            .require(&self.project_id, "tasks.write")
            .or_else(|_| session.require(&self.project_id, "interactions"))
    }
}
impl Call for hub_protocol::Edit {}
impl Call for hub_protocol::QueueEnqueue {}
impl Call for hub_protocol::QueueDequeue {}
impl Call for hub_protocol::QueueResume {}
impl Call for hub_protocol::MessagesList {}
impl Call for hub_protocol::MessagesEnqueue {}
impl Call for hub_protocol::MessagesEdit {}
impl Call for hub_protocol::MessagesMove {}
impl Call for hub_protocol::MessagesRemove {}
impl Call for hub_protocol::MessagesResume {}
impl Call for hub_protocol::Stop {}
impl Call for hub_protocol::Archive {}
impl Call for hub_protocol::Approvals {}

impl Call for hub_protocol::context::ConfirmStart {
    fn selected(&self) -> bool {
        self.start.preview_id.contains(":cli:")
    }
    fn prepared(&self) -> bool {
        self.start.preview_id.starts_with("context:confirm:git:")
    }
}
impl Call for hub_protocol::context::ConfirmPreview {
    fn selected(&self) -> bool {
        self.preview.agent != "fixture"
    }
    fn prepared(&self) -> bool {
        self.preview.target.base == "prepared"
    }

    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        if self.confirm_method != hub_protocol::context::ConfirmMethod::Start {
            return Err(Kind::Unsupported);
        }
        self.preview.authorize(session)
    }
    fn accept(
        self,
        reply: &mut Self::Output,
        session: &mut Option<Session>,
        now: Timestamp,
    ) -> Result<(), Kind> {
        self.preview.accept(reply, session, now)
    }
}

impl Call for hub_protocol::context::ConfirmEnqueue {
    fn selected(&self) -> bool {
        self.enqueue.preview_id.contains(":cli:")
    }
    fn prepared(&self) -> bool {
        self.enqueue.preview_id.starts_with("context:confirm:git:")
    }
}
impl Call for hub_protocol::context::EnqueuePreview {
    fn selected(&self) -> bool {
        self.preview.agent != "fixture"
    }
    fn prepared(&self) -> bool {
        self.preview.target.base == "prepared"
    }

    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        if self.confirm_method != hub_protocol::context::ConfirmMethod::Enqueue {
            return Err(Kind::Unsupported);
        }
        self.preview.authorize(session)
    }
    fn accept(
        self,
        reply: &mut Self::Output,
        session: &mut Option<Session>,
        now: Timestamp,
    ) -> Result<(), Kind> {
        self.preview.accept(reply, session, now)
    }
}

impl Call for hub_protocol::git::Preview {
    fn accept(
        self,
        reply: &mut Self::Output,
        session: &mut Option<Session>,
        _: Timestamp,
    ) -> Result<(), Kind> {
        if session
            .as_ref()
            .is_some_and(|s| s.root == reply.actual_root)
        {
            Ok(())
        } else {
            Err(Kind::WrongProject)
        }
    }
}
impl Call for hub_protocol::git::Prepare {}
impl Call for hub_protocol::git::Lookup {}
impl Call for hub_protocol::git::Status {}
impl Call for hub_protocol::review::Get {}
impl Call for hub_protocol::review::Diff {}
impl Call for hub_protocol::review::Checks {}
impl Call for hub_protocol::review::File {}
impl Call for hub_protocol::review::Preview {
    fn validate_selection(response: &Self::Output) -> bool {
        response.execution.as_ref().is_some_and(|e| {
            e.policy == "configured"
                && e.approval == "provider"
                && e.network
                && !e.cli.trim().is_empty()
                && !e.agent.trim().is_empty()
                && e.checks.iter().all(|c| !c.trim().is_empty())
        })
    }
}
impl Call for hub_protocol::review::Rework {}
impl Call for hub_protocol::review::Accept {}

impl Call for hub_protocol::git::SelectedCreate {
    fn prepared(&self) -> bool {
        self.git_mode.is_some()
    }
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        self.validate()?;
        let grant = session.ok_or(Kind::AccessDenied)?;
        grant.require(&self.project_id, "tasks.read")?;
        grant.require(&self.project_id, "tasks.write")
    }
}

impl Call for hub_protocol::g06::List {}
impl Call for hub_protocol::g06::Save {}
impl Call for hub_protocol::g06::Delete {}
impl Call for hub_protocol::g06::TemplatePreview {}
impl Call for hub_protocol::g06::Preview {}
impl Call for hub_protocol::g06::Assign {}
impl Call for hub_protocol::g06::SecondOpinion {}
impl Call for hub_protocol::g06::OpinionPreview {}
impl Call for hub_protocol::g06::OpinionStart {}
impl Call for hub_protocol::g07::Teams {}
impl Call for hub_protocol::g07::PlanQuery {}
impl Call for hub_protocol::g07::TeamPreview {}
impl Call for hub_protocol::g07::Open {}
impl Call for hub_protocol::g07::Repositories {}
impl Call for hub_protocol::g07::RepositoryPreview {}
impl Call for hub_protocol::g07::Start {}
impl Call for hub_protocol::g07::Resume {}
impl Call for hub_protocol::g07::Handoff {}
impl Call for hub_protocol::g07::SetRepositories {}
impl Call for hub_protocol::g08::List {}
impl Call for hub_protocol::g08::Get {}
impl Call for hub_protocol::g08::Publish {}
impl Call for hub_protocol::g08::Stop {}
impl Call for hub_protocol::g08::CreateTask {}

impl Call for hub_protocol::g08::Page {}
impl Call for hub_protocol::g08::ReceiptQuery {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        let grant = session.ok_or(Kind::AccessDenied)?;
        grant.require(&self.project_id, "tasks.read")?;
        grant.require(&self.project_id, "automation.read")?;
        grant.require(
            &self.project_id,
            match self.action.as_str() {
                "automation.stop" | "automation.create_task" => "tasks.write",
                "automation.publish" => "automation.publish",
                _ => return Err(Kind::Unsupported),
            },
        )
    }
}
impl Call for hub_protocol::context::ProfilePreview {
    fn selected(&self) -> bool {
        self.preview.agent != "fixture"
    }
    fn prepared(&self) -> bool {
        self.preview.target.base == "prepared"
    }

    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        if self.rule_profile.prefix().is_err() || self.preview.agent == "fixture" {
            return Err(Kind::Unsupported);
        }
        self.preview.authorize(session)
    }
    fn accept(
        self,
        reply: &mut Self::Output,
        session: &mut Option<Session>,
        now: Timestamp,
    ) -> Result<(), Kind> {
        self.preview.accept(reply, session, now)
    }
}

fn followup_access(
    q: &hub_protocol::context::FollowupPreview,
    session: Option<&Session>,
) -> Result<(), Kind> {
    q.validate()?;
    let grant = session.ok_or(Kind::AccessDenied)?;
    grant.require(&q.project_id, "tasks.read")?;
    grant.require(&q.project_id, "tasks.write")?;
    if q.confirm_method.starts_with("messages.") {
        grant.require(&q.project_id, "messages")?;
    }
    Ok(())
}
impl Call for hub_protocol::context::FollowupPreview {
    fn authorize(&self, session: Option<&Session>) -> Result<(), Kind> {
        followup_access(self, session)
    }
}
macro_rules! followup_call {
    ($($ty:ident),*)=>{$(
        impl Call for hub_protocol::context::$ty{
            fn authorize(&self,session:Option<&Session>)->Result<(),Kind>{
                if self.preview.confirm_method!=Self::NAME{return Err(Kind::Unsupported);}
                followup_access(&self.preview,session)
            }
        }
    )*}
}
followup_call!(
    ConfirmRetry,
    ConfirmResume,
    ConfirmQueueResume,
    ConfirmMessage,
    ConfirmMessagesResume
);

pub(crate) fn check_native_request(caps: &[String], actions: &[String]) -> Result<(), Kind> {
    let has = |c: &str| caps.iter().any(|a| a == c);
    if has("execution.workspace")
        && actions.iter().any(|s| s == "acp")
        && (actions != ["tasks.read", "tasks.write", "interactions", "acp"]
            || caps.iter().any(|s| s == "remote")
            || ![
                "tasks.read",
                "tasks.write",
                "interactions",
                "acp",
                "acp.workspace",
                "acp.history",
                "context.effective",
            ]
            .into_iter()
            .all(has))
    {
        return Err(Kind::Unsupported);
    }
    let review = actions.iter().any(|a| a == "review");
    let git = actions.iter().any(|a| a == "git.prepare");
    if !has("execution.workspace") || !(git || review) {
        return Ok(());
    }
    let base = [
        "tasks.read",
        "tasks.write",
        "access.session",
        "git.prepare",
        "git.context",
    ]
    .into_iter()
    .all(has);
    let supported = if review {
        git && has("review") && has("review.checkout")
    } else {
        has("execution.shared") || has("execution.isolated")
    };
    if !base || !supported {
        return Err(Kind::Unsupported);
    }
    Ok(())
}

#[test]
fn no_native_review_request_without_tools() {
    let actions = ["tasks.read", "tasks.write", "git.prepare", "review"].map(String::from);
    let mut caps = actions.to_vec();
    caps.extend(
        [
            "execution.workspace",
            "execution.shared",
            "execution.isolated",
            "access.session",
            "git.context",
            "review.checkout",
        ]
        .map(String::from),
    );
    assert!(check_native_request(&caps, &actions).is_ok());
    for mode in ["execution.shared", "execution.isolated"] {
        caps.retain(|c| c != mode);
        assert!(check_native_request(&caps, &actions).is_ok());
        assert_eq!(
            check_native_request(&caps, &actions[..3]).is_ok(),
            mode == "execution.shared"
        );
    }
    for name in ["git.prepare", "review", "review.checkout", "git.context"] {
        let mut partial = caps.clone();
        partial.retain(|c| c != name);
        assert!(check_native_request(&partial, &actions).is_err());
        assert!(check_native_request(&partial, &actions[..2]).is_ok());
    }
}

#[test]
fn native_acp_requires_exact_actions_and_capabilities() {
    let actions = ["tasks.read", "tasks.write", "interactions", "acp"].map(str::to_string);
    let mut caps = actions.to_vec();
    caps.extend(
        [
            "execution.workspace",
            "acp.workspace",
            "acp.history",
            "context.effective",
        ]
        .map(str::to_string),
    );
    assert!(check_native_request(&caps, &actions).is_ok());
    for cap in [
        "acp.workspace",
        "acp.history",
        "context.effective",
        "interactions",
    ] {
        let mut missing = caps.clone();
        missing.retain(|c| c != cap);
        assert!(check_native_request(&missing, &actions).is_err());
    }
    let mut other = actions.clone();
    other.swap(0, 1);
    assert!(check_native_request(&caps, &other).is_err());
    caps.push("remote".into());
    assert!(check_native_request(&caps, &actions).is_err());
}
