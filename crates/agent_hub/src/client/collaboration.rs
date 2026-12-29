use super::ssh::Location as Directory;
use super::{
    acp::Chat,
    connection::{Connection, Endpoint, restricted_execution},
    git_preview::{agent_list, available_agents, execution_agents, failure},
    review::grant,
};
use anyhow::{Context, Result, bail, ensure};
pub use hub_protocol::{AgentInfo, Counter, TaskOptions, context::Source, g06 as wire};
use hub_protocol::{
    GetTask, GetTaskReply, OperationId, Receipt, Resolved,
    context::{Rules, RulesQuery},
    g06::Execution,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    Chat,
    Handoff,
    Templates,
}
impl Feature {
    fn name(self) -> &'static str {
        match self {
            Self::Chat => "acp",
            Self::Handoff => "handoff",
            Self::Templates => "templates",
        }
    }
    fn actions(self, git: bool) -> Vec<String> {
        let mut names = vec!["tasks.read", "tasks.write"];
        if self == Self::Chat {
            names.push("interactions");
        }
        if git {
            names.push("git.prepare");
        }
        names.push(self.name());
        names.into_iter().map(String::from).collect()
    }
}

#[derive(Clone)]
pub struct Scoped<T> {
    scope: Uuid,
    value: T,
}
impl<T> std::ops::Deref for Scoped<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}
impl<T> Scoped<T> {
    fn check(&self, scope: Uuid) -> Result<()> {
        ensure!(self.scope == scope, "Session changed");
        Ok(())
    }
}
pub type Version = Scoped<wire::Version>;
pub type TemplatePlan = Scoped<wire::TemplatePlan>;

#[derive(Debug)]
pub struct ChangedChat;
impl std::fmt::Display for ChangedChat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Chat attempt changed")
    }
}
impl std::error::Error for ChangedChat {}
#[derive(Debug)]
pub struct HistoryUnavailable;
impl std::fmt::Display for HistoryUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Chat history unavailable")
    }
}
impl std::error::Error for HistoryUnavailable {}

pub struct Session {
    git: bool,
    scope: Uuid,
    endpoint: Endpoint,
    connection: Connection,
    project: Resolved,
    binding: String,
    feature: Feature,
    root: PathBuf,
    directory: Directory,
    valid: Arc<AtomicBool>,
    opinion_launch: Option<(wire::OpinionPreview, wire::OpinionPlan)>,
    proposal: Option<(wire::Preview, wire::Plan)>,
    pending: Option<Write>,
    receipts: Receipts,
}
#[derive(Clone, Default)]
pub struct Receipts(Arc<std::sync::Mutex<Vec<Outstanding>>>);
struct Outstanding {
    endpoint: Endpoint,
    directory: Directory,
    root: PathBuf,
    command: Write,
}
#[derive(Clone)]
enum Write {
    Assign(wire::Assign),
    Opinion(wire::SecondOpinion),
    Start(wire::OpinionStart),
    Save(wire::Save),
    Delete(wire::Delete),
}

impl Write {
    fn id(&self) -> Uuid {
        match self {
            Self::Assign(request) => request.operation_id.0,
            Self::Opinion(request) => request.operation_id.0,
            Self::Start(request) => request.operation_id.0,
            Self::Save(request) => request.operation_id.0,
            Self::Delete(request) => request.operation_id.0,
        }
    }
    fn target(&self) -> (Feature, &str) {
        match self {
            Self::Assign(request) => (Feature::Handoff, &request.preview.task_id),
            Self::Opinion(request) => (Feature::Handoff, &request.preview.task_id),
            Self::Start(request) => (Feature::Handoff, &request.preview.task_id),
            Self::Save(_) | Self::Delete(_) => (Feature::Templates, ""),
        }
    }
    fn rebind(&mut self, project: hub_protocol::ProjectId) {
        match self {
            Self::Assign(request) => request.preview.project_id = project,
            Self::Opinion(request) => request.preview.project_id = project,
            Self::Start(request) => request.preview.project_id = project,
            Self::Save(request) => request.project_id = project,
            Self::Delete(request) => request.project_id = project,
        }
    }
    fn verify_change(&self, change: &wire::Change) -> Result<()> {
        use hub_protocol::Method;
        match self {
            Self::Save(command) => command.check(change),
            Self::Delete(command) => command.check(change),
            _ => bail!("Missing template operation"),
        }
        .map_err(|_| anyhow::anyhow!("Template receipt mismatch"))
    }
}
impl Outstanding {
    fn matches(
        &self,
        endpoint: &Endpoint,
        directory: &Directory,
        root: &Path,
        target: (Feature, &str),
    ) -> bool {
        self.command.target() == target
            && self.root == root
            && self.endpoint.same_profile(endpoint)
            && self.directory.same_directory(directory)
    }
}
impl Session {
    pub fn open(
        endpoint: Endpoint,
        root: &Path,
        valid: Arc<AtomicBool>,
        feature: Feature,
        git: bool,
    ) -> Result<Self> {
        ensure!(
            !git || feature != Feature::Templates,
            "Unexpected Git access"
        );
        let directory = endpoint.guard(root)?;
        ensure!(valid.load(Ordering::Acquire), "Access revoked");
        let mut connection = endpoint.extension(feature.name())?;
        if feature == Feature::Chat {
            ensure!(
                !endpoint.is_remote()
                    && super::connection::local_chat_supported(connection.welcome(), git),
                "ACP unavailable"
            );
        }
        ensure!(
            !restricted_execution(connection.welcome())
                || feature == Feature::Chat
                || (feature == Feature::Handoff
                    && !git
                    && super::connection::NativeExecution::from_welcome(connection.welcome())
                        .second_opinion),
            "Unsupported collaboration"
        );
        let (project, binding) = grant(
            &mut connection,
            root,
            &directory,
            &valid,
            feature.actions(git),
        )?;
        let mut session = Self {
            git,
            endpoint,
            connection,
            project,
            binding,
            feature,
            root: root.into(),
            directory,
            valid,
            opinion_launch: None,
            proposal: None,
            scope: Uuid::new_v4(),
            pending: None,
            receipts: Receipts::default(),
        };
        session.refresh(feature)?;
        Ok(session)
    }
    pub fn attach_receipts(&mut self, receipts: Receipts, task: &str) -> Result<()> {
        self.check(self.feature)?;
        let mut pending = receipts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt lock"))?
            .iter()
            .find(|item| {
                item.matches(
                    &self.endpoint,
                    &self.directory,
                    &self.root,
                    (self.feature, task),
                )
            })
            .map(|item| item.command.clone());
        if let Some(command) = &mut pending {
            command.rebind(self.project.project_id.clone());
        }
        self.pending = pending;
        self.receipts = receipts;
        Ok(())
    }
    fn register(&mut self, command: Write) -> Result<()> {
        let mut items = self
            .receipts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt lock"))?;
        ensure!(
            !items.iter().any(|item| item.matches(
                &self.endpoint,
                &self.directory,
                &self.root,
                command.target()
            )),
            "Reconcile first"
        );
        use super::journal::{Action, Record, Store};
        let record = match &command {
            Write::Start(request) => Record::opinion_start(request),
            Write::Assign(r) => Record::new(
                command.id(),
                Action::Assign,
                &r.preview.task_id,
                r.preview.expected_revision.0,
            ),
            Write::Opinion(r) => Record::new(
                command.id(),
                Action::Opinion,
                &r.preview.task_id,
                r.preview.expected_revision.0,
            ),
            Write::Save(r) => Record::new(
                command.id(),
                Action::Save,
                &r.template.template_id,
                r.expected_revision.0,
            ),
            Write::Delete(r) => Record::new(
                command.id(),
                Action::Delete,
                &r.template_id,
                r.expected_revision.0,
            ),
        };
        Store::open(&self.endpoint, &self.root, self.connection.welcome())?.begin(&record)?;
        items.push(Outstanding {
            endpoint: self.endpoint.clone(),
            directory: self.directory.clone(),
            root: self.root.clone(),
            command: command.clone(),
        });
        self.pending = Some(command);
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let id = self.unresolved().context("No receipt")?;
        super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
            .finish(id)?;
        self.receipts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt lock"))?
            .retain(|item| {
                item.command.id() != id
                    || !item.endpoint.same_profile(&self.endpoint)
                    || item.root != self.root
            });
        self.pending = None;
        Ok(())
    }
    fn check(&self, feature: Feature) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.feature == feature
                && self.valid.load(Ordering::Acquire)
                && self.directory.matches(&self.root),
            "Access changed"
        );
        Ok(())
    }
    fn require_launch_policy(&self) -> Result<()> {
        ensure!(
            !self.endpoint.is_working()
                || super::git_preview::effective_context(self.connection.welcome()),
            super::git_preview::MISSING_POLICY
        );
        Ok(())
    }
    fn refresh(&mut self, feature: Feature) -> Result<()> {
        self.check(feature)?;
        self.connection
            .client
            .subscribe(self.project.project_id.clone())
            .map_err(failure)
    }
    pub fn restricted_execution(&self) -> bool {
        restricted_execution(self.connection.welcome())
    }

    pub fn task(&mut self, id: &str) -> Result<GetTaskReply> {
        ensure!(
            self.feature != Feature::Templates,
            "Task access unavailable"
        );
        self.refresh(self.feature)?;
        let project_id = self.project.project_id.clone();
        let reply = self
            .connection
            .client
            .call(GetTask {
                project_id: project_id.clone(),
                task_id: id.into(),
            })
            .map_err(failure)?;
        let view = self.connection.client.view().context("No subscription")?;
        let mut matching = view.tasks.iter().filter(|row| row.task_id == id);
        let row = matching.next().context("Missing task")?;
        ensure!(
            matching.next().is_none()
                && reply.project_id == project_id
                && view.project_id == project_id
                && reply.task.task_id == id
                && !reply.task.archived
                && reply.task.revision.0 == row.revision.0
                && reply.task.opinion_of == row.opinion_of,
            "Task changed"
        );
        let mut reply = reply;
        reply.task.allowed_actions.retain(|name| {
            row.allowed_actions.contains(name)
                && (!self.restricted_execution() || name != "tasks.assign")
        });
        self.check(self.feature)?;
        Ok(reply)
    }
    pub fn chat(
        mut self,
        id: &str,
        resume: Option<super::acp::Bookmark>,
        fresh: bool,
    ) -> Result<Chat> {
        let mut chat = self.prepare_chat(id, resume, fresh)?;
        if chat.native.is_some() {
            // The native owner revokes the grant when the requesting connection closes.
            chat.grant = std::sync::Mutex::new(Some(Box::new(self)));
        }
        Ok(chat)
    }

    fn prepare_chat(
        &mut self,
        id: &str,
        mut resume: Option<super::acp::Bookmark>,
        fresh: bool,
    ) -> Result<Chat> {
        self.check(Feature::Chat)?;
        self.require_launch_policy()?;
        let detail = self.task(id)?;
        let view = self
            .connection
            .client
            .view()
            .context("Missing subscription")?;
        let mut active = view.active.iter().filter(|item| item.task_id == id);
        let selected_run = active.next().cloned();
        let current = selected_run.as_ref();
        ensure!(active.next().is_none(), "Ambiguous run");
        if let Some(saved) = &resume {
            ensure!(
                saved.matches(id, &self.root) && saved.link.project_id == self.project.project_id.0,
                "Wrong chat project"
            );
        }
        ensure!(!self.endpoint.is_remote(), "Local chat required");
        let store =
            super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
                .chat_store(detail.backend.as_deref().context("Missing executor")?);
        let mut recovered = if let Some(store) = &store {
            store.read_chat(id)?
        } else {
            None
        };
        let latest = detail
            .attempts
            .iter()
            .map(|attempt| attempt.run.get())
            .max();
        let mut pending = None;
        if self.restricted_execution() && !fresh && current.is_some() {
            let (session, run) = recovered.as_mut().context("No saved chat")?;
            let (operation, base) = store
                .as_ref()
                .and_then(|store| store.chat_store(session))
                .context("Missing recovery journal")?
                .read_chat(id)?
                .context("Missing operation")?;
            ensure!(
                latest.is_some() && base < latest && (*run == base || *run == latest),
                "Unexpected ACP attempt"
            );
            pending = Some(Uuid::parse_str(&operation)?);
            if *run != latest {
                *run = latest;
                resume = None;
            }
        }
        if fresh {
            ensure!(current.is_none(), "Current chat must be preserved");
            resume = None;
            recovered = None;
        } else if current.is_none() && recovered.as_ref().is_some_and(|(_, run)| *run != latest) {
            return Err(ChangedChat.into());
        }
        if current.is_none()
            && recovered.as_ref().is_some_and(|(_, run)| run.is_some())
            && !self
                .connection
                .welcome()
                .capabilities
                .iter()
                .any(|name| name == "acp.history")
        {
            return Err(HistoryUnavailable.into());
        }
        if let Some((session, run)) = &recovered {
            ensure!(
                *run == latest
                    && current.is_none_or(
                        |active| active.run.map(|value| value.get()) == *run && run.is_some()
                    ),
                "Chat attempt changed"
            );
            if let Some(saved) = &resume {
                ensure!(
                    saved.session == *session && saved.link.run == *run,
                    "Chat changed"
                );
            }
        } else if store.is_some() && resume.is_some() {
            return Err(ChangedChat.into());
        }
        let action = if current.is_some() {
            "acp.resume"
        } else {
            "acp"
        };
        ensure!(
            detail
                .task
                .allowed_actions
                .iter()
                .any(|name| name == action)
                && matches!(
                    (self.git, detail.git_mode.as_deref()),
                    (false, Some("workspace")) | (true, Some("shared" | "isolated"))
                ),
            "Chat unavailable"
        );
        let continuation = !detail.attempts.is_empty();
        let prompt = if continuation {
            String::new()
        } else {
            detail
                .prompt
                .filter(|text| !text.is_empty())
                .context("Missing task prompt")?
        };
        let native = if self.restricted_execution() {
            ensure!(
                !self.git
                    && detail.task.opinion_of.is_none()
                    && detail.prepared.is_none()
                    && detail.backend.as_deref() == Some("claude")
                    && self.rules()?.workflow.is_none(),
                "Native ACP requires Claude Workspace without Workflow"
            );
            let mut agents = self
                .agents()?
                .into_iter()
                .filter(|agent| agent.backend == "claude" && agent.reason.is_none());
            let cli = agents
                .next()
                .and_then(|agent| agent.cli)
                .context("Claude unavailable")?;
            ensure!(
                agents.next().is_none() && Path::new(&cli).is_absolute(),
                "Ambiguous Claude executable"
            );
            let confirmed = self.task(id)?;
            ensure!(
                confirmed.task.revision.0 == detail.task.revision.0
                    && confirmed
                        .task
                        .allowed_actions
                        .iter()
                        .any(|name| name == action),
                "Chat changed"
            );
            let (pid, profile) = self.connection.chat_owner()?;
            Some(super::acp::NativeChat {
                pid,
                profile,
                cli,
                options: detail.options,
            })
        } else {
            None
        };
        let mut chat = Chat::new(
            self.endpoint.installation()?,
            self.root.clone(),
            self.binding.clone(),
            self.project.project_id.0.clone(),
            id.into(),
            prompt,
            self.valid.clone(),
        )?;
        let profile = Endpoint::working_profile().context("Profile unavailable")?;
        ensure!(profile == self.endpoint.profile_path(), "Profile changed");
        chat.native = native;
        chat.profile = Some(crate::memory::Directory::capture(&profile)?);
        self.check(Feature::Chat)?;
        chat.check()?;
        if resume.is_none()
            && let Some((session, run)) = recovered
        {
            resume = Some(chat.restored(
                session,
                run,
                current.map(|active| active.run_token.0.clone()),
            ));
        }
        if let Some(active) = current {
            let saved = resume.as_mut().context("No active session")?;
            if let Some(operation) = pending {
                ensure!(
                    saved.operation.is_none_or(|old| old == operation),
                    "ACP operation changed"
                );
                saved.operation = Some(operation);
            }
            ensure!(
                saved.link.run_token.as_ref() == Some(&active.run_token.0)
                    && active.run.map(|run| run.get()) == saved.link.run
                    && saved.link.run.is_some(),
                "Wrong active run"
            );
        } else if let Some(saved) = &mut resume {
            saved.mark_inactive();
        }
        chat.workspace = detail.git_mode.context("Missing workspace")?;
        ensure!(
            chat.workspace != "isolated",
            super::git_preview::NO_SOURCE_PROTECTION
        );
        chat.requires_effective = self
            .connection
            .welcome()
            .capabilities
            .iter()
            .any(|name| name == "context.effective");
        chat.store = store;
        chat.resume = resume;
        chat.continuation = continuation;
        chat.opinion = detail.task.opinion_of.is_some();
        Ok(chat)
    }
    pub fn alternatives(
        &mut self,
        current: Option<&str>,
    ) -> Result<(Vec<AgentInfo>, Option<String>)> {
        self.check(Feature::Handoff)?;
        let agents = agent_list(&mut self.connection, &self.project)?;
        let exhausted = exhausted_backend(current, &agents);
        Ok((
            execution_agents(agents, self.restricted_execution()),
            exhausted,
        ))
    }
    pub fn agents(&mut self) -> Result<Vec<AgentInfo>> {
        self.refresh(self.feature)?;
        available_agents(&mut self.connection, &self.project)
    }
    pub fn rules(&mut self) -> Result<Rules> {
        self.check(self.feature)?;
        let rules = self
            .connection
            .client
            .call(RulesQuery {
                project_id: self.project.project_id.clone(),
            })
            .map_err(failure)?;
        ensure!(rules.project_id == self.project.project_id, "Wrong project");
        Ok(rules)
    }
    fn verify(
        &mut self,
        execution: &Execution,
        options: &TaskOptions,
        revision: u64,
        checks: Checks,
    ) -> Result<()> {
        let rules = self.rules()?;
        ensure!(rules.rules_revision.0 == revision, "Rules changed");
        validate_checks(&rules, &execution.checks, checks)?;
        ensure!(
            execution.policy == "configured"
                && execution.approval == "provider"
                && (execution.network
                    || (matches!(checks, Checks::Template(_))
                        && execution.workspace == "isolated"
                        && !execution.source_writable
                        && execution
                            .effective
                            .as_ref()
                            .is_some_and(|policy| !policy.network
                                && !policy.source_writable
                                && policy.valid(&execution.agent)))
                    || (matches!(checks, Checks::Opinion)
                        && execution.workspace == "temporary"
                        && !execution.source_writable
                        && execution.checks.is_empty()))
                && self
                    .agents()?
                    .iter()
                    .any(|item| item.backend == execution.agent
                        && item.cli.as_ref() == Some(&execution.cli)
                        && same_model(
                            options.model.as_deref(),
                            item.model.as_deref(),
                            execution.model.as_deref()
                        )),
            "Executor changed"
        );
        Ok(())
    }
    pub fn catalog(&mut self) -> Result<Vec<Version>> {
        self.refresh(Feature::Templates)?;
        let catalog = self
            .connection
            .client
            .call(wire::List {
                project_id: self.project.project_id.clone(),
            })
            .map_err(failure)?;
        self.check(Feature::Templates)?;
        Ok(catalog
            .items
            .into_iter()
            .map(|value| Scoped {
                scope: self.scope,
                value,
            })
            .collect())
    }
    pub fn template(&mut self, template: wire::Template, revision: u64) -> Result<TemplatePlan> {
        self.refresh(Feature::Templates)?;
        let rules = self.rules()?;
        validate_template(&rules, template.verification)?;
        let rules_revision = rules.rules_revision;
        self.check(Feature::Templates)?;
        let plan = self
            .connection
            .client
            .call(wire::TemplatePreview {
                project_id: self.project.project_id.clone(),
                expected_revision: Counter(revision),
                rules_revision,
                template,
            })
            .map_err(template_error)?;
        self.verify(
            &plan.execution,
            &plan.template.options,
            plan.rules_revision.0,
            Checks::Template(plan.template.verification),
        )?;
        Ok(Scoped {
            scope: self.scope,
            value: plan,
        })
    }
    pub fn save(&mut self, plan: TemplatePlan) -> Result<wire::Change> {
        plan.check(self.scope)?;
        let plan = plan.value;
        ensure!(plan.project_id == self.project.project_id, "Wrong project");
        self.check(Feature::Templates)?;
        ensure!(self.pending.is_none(), "Unresolved write");
        self.verify(
            &plan.execution,
            &plan.template.options,
            plan.rules_revision.0,
            Checks::Template(plan.template.verification),
        )?;
        self.register(Write::Save(wire::Save {
            project_id: self.project.project_id.clone(),
            operation_id: OperationId(Uuid::new_v4()),
            expected_revision: plan.revision,
            rules_revision: plan.rules_revision,
            template: plan.template,
        }))?;
        self.submit_template()
    }
    pub fn delete(&mut self, version: &Version) -> Result<wire::Change> {
        version.check(self.scope)?;
        self.check(Feature::Templates)?;
        ensure!(
            self.pending.is_none() && !version.builtin && version.template.is_some(),
            "Unavailable"
        );
        self.register(Write::Delete(wire::Delete {
            project_id: self.project.project_id.clone(),
            operation_id: OperationId(Uuid::new_v4()),
            expected_revision: version.revision,
            template_id: version.template_id.clone(),
        }))?;
        self.submit_template()
    }
    pub fn can_read_receipt(&self) -> bool {
        self.feature != Feature::Templates
            || self
                .connection
                .welcome()
                .capabilities
                .iter()
                .any(|name| name == "templates.receipt")
    }
    pub fn finish_manual_template_review(&mut self) -> Result<()> {
        self.check(Feature::Templates)?;
        ensure!(!self.can_read_receipt(), "Receipt lookup available");
        self.finish()
    }
    pub fn reconcile_template(&mut self) -> Result<wire::Change> {
        self.refresh(Feature::Templates)?;
        ensure!(self.can_read_receipt(), "Receipt lookup unavailable");
        let command = self
            .pending
            .as_ref()
            .context("Missing template operation")?;
        let change = self
            .connection
            .client
            .call(wire::TemplateReceipt {
                project_id: self.project.project_id.clone(),
                operation_id: OperationId(command.id()),
            })
            .map_err(template_error)?;
        command.verify_change(&change)?;
        self.finish()?;
        Ok(change)
    }
    fn submit_template(&mut self) -> Result<wire::Change> {
        self.check(Feature::Templates)?;
        if self.connection.client.view().is_none() {
            self.refresh(Feature::Templates)?;
        }
        let result = match &self.pending {
            Some(Write::Save(request)) => self.connection.client.call(request.clone()),
            Some(Write::Delete(request)) => self.connection.client.call(request.clone()),
            _ => bail!("Missing template operation"),
        };
        if result.is_ok() || result.as_ref().is_err_and(rejected) {
            self.finish()?;
        }
        result.map_err(template_error)
    }
}

#[derive(Clone, Copy)]
enum Checks {
    Project,
    Template(bool),
    Opinion,
}
fn verify_opinion(
    request: &wire::OpinionPreview,
    agent: &AgentInfo,
    plan: &wire::OpinionPlan,
) -> Result<()> {
    use hub_protocol::Method;
    request
        .check(plan)
        .map_err(|_| anyhow::anyhow!("Opinion preview changed"))?;
    ensure!(
        Path::new(&plan.execution.cli).is_absolute()
            && !plan.execution.cli.contains(char::is_control)
            && agent.backend == plan.backend
            && agent.reason.is_none()
            && agent.state == "available"
            && agent.cli.as_ref() == Some(&plan.execution.cli)
            && agent.model == plan.execution.model,
        "Executor changed"
    );
    Ok(())
}

fn validate_template(rules: &Rules, required: bool) -> Result<()> {
    ensure!(
        !rules.isolate_new_tasks,
        "Automatic isolation not supported"
    );
    ensure!(
        !required || rules.workflow.is_some(),
        "Project check required"
    );
    Ok(())
}
pub(super) fn project_checks_match(rules: &Rules, checks: &[String]) -> bool {
    validate_checks(rules, checks, Checks::Project).is_ok()
}

fn validate_checks(rules: &Rules, checks: &[String], policy: Checks) -> Result<()> {
    if let Checks::Template(required) = policy {
        validate_template(rules, required)?;
    }
    if matches!(policy, Checks::Opinion) || rules.workflow.is_none() {
        ensure!(checks.is_empty(), "Unexpected checks");
    } else {
        let command = rules
            .workflow
            .as_ref()
            .and_then(|workflow| workflow.get("command"))
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty() && !value.contains('\0'))
            .context("Invalid verification command")?;
        ensure!(
            matches!(checks,[only] if only==command),
            "Verification changed"
        );
    }
    Ok(())
}
fn same_model(explicit: Option<&str>, inherited: Option<&str>, shown: Option<&str>) -> bool {
    explicit.or(inherited) == shown
}
#[derive(Debug)]
pub struct TemplateChanged;
impl std::fmt::Display for TemplateChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Template changed")
    }
}
impl std::error::Error for TemplateChanged {}

fn template_error(error: hub_client::Error) -> anyhow::Error {
    if matches!(&error, hub_client::Error::Remote(remote) if remote.data.kind == hub_protocol::Kind::StaleRevision)
    {
        anyhow::anyhow!(TemplateChanged)
    } else {
        failure(error)
    }
}

fn exhausted_backend(current: Option<&str>, agents: &[AgentInfo]) -> Option<String> {
    let backend = current?;
    agents
        .iter()
        .any(|agent| {
            agent.backend == backend
                && agent.state == "unavailable"
                && agent.reason.as_deref() == Some("quota_exhausted")
        })
        .then(|| backend.to_owned())
}

fn rejected(error: &hub_client::Error) -> bool {
    super::journal::rejected(error)
}
pub struct Selection {
    pub task_id: String,
    pub revision: u64,
    pub rules_revision: u64,
    pub opinion: bool,
    pub backend: String,
    pub options: TaskOptions,
    pub summary: String,
    pub runs: Vec<u32>,
    pub sources: Vec<Source>,
}

impl Session {
    fn eligible(&mut self, request: &wire::Preview) -> Result<String> {
        self.check(Feature::Handoff)?;
        let task = self.task(&request.task_id)?;
        ensure!(
            (!self.restricted_execution()
                || (request.action == "tasks.second_opinion" && task.task.opinion_of.is_none()))
                && task.task.allowed_actions.contains(&request.action)
                && task.task.revision.0 == request.expected_revision.0
                && request
                    .runs
                    .iter()
                    .all(|run| task
                        .attempts
                        .iter()
                        .any(|attempt| attempt.run.get() == *run
                            && attempt.task_id == request.task_id)),
            "Task changed"
        );
        ensure!(
            self.rules()?.rules_revision.0 == request.rules_revision.0,
            "Rules changed"
        );
        ensure!(
            self.agents()?
                .iter()
                .any(|agent| agent.backend == request.backend),
            "Executor unavailable"
        );
        self.check(Feature::Handoff)?;
        if request.action == "tasks.second_opinion" {
            return Ok("temporary".into());
        }
        let mode = task.git_mode.context("Missing workspace")?;
        ensure!(mode != "isolated", super::git_preview::NO_SOURCE_PROTECTION);
        ensure!(
            matches!(
                (self.git, mode.as_str()),
                (false, "workspace") | (true, "shared" | "isolated")
            ),
            "Wrong workspace"
        );
        Ok(mode)
    }
    pub fn preview(&mut self, selection: Selection) -> Result<wire::Plan> {
        self.opinion_launch = None;
        self.proposal = None;
        ensure!(self.pending.is_none(), "Unresolved write");
        let request = wire::Preview {
            project_id: self.project.project_id.clone(),
            task_id: selection.task_id,
            expected_revision: Counter(selection.revision),
            rules_revision: Counter(selection.rules_revision),
            action: if selection.opinion {
                "tasks.second_opinion"
            } else {
                "tasks.assign"
            }
            .into(),
            backend: selection.backend,
            options: selection.options,
            summary: selection.summary,
            runs: selection.runs,
            sources: selection.sources,
        };
        let workspace = self.eligible(&request)?;
        let plan = self
            .connection
            .client
            .call(request.clone())
            .map_err(failure)?;
        self.verify(
            &plan.execution,
            &request.options,
            plan.rules_revision.0,
            if selection.opinion {
                Checks::Opinion
            } else {
                Checks::Project
            },
        )?;
        ensure!(
            workspace == plan.execution.workspace
                && (!self.git || selection.opinion || plan.limitations.len() >= 2),
            "Checkout changed"
        );
        self.proposal = Some((request, plan.clone()));
        Ok(plan)
    }
    fn opinion_target(&mut self, id: &str) -> Result<(wire::OpinionPreview, AgentInfo)> {
        self.check(Feature::Handoff)?;
        ensure!(
            !self.git
                && !self.endpoint.is_remote()
                && super::connection::NativeExecution::from_welcome(self.connection.welcome())
                    .second_opinion,
            "Temporary execution unavailable"
        );
        let detail = self.task(id)?;
        ensure!(
            detail.task.status == hub_protocol::TaskStatus::Planned
                && detail.attempts.is_empty()
                && detail.prepared.is_none()
                && detail
                    .task
                    .allowed_actions
                    .iter()
                    .any(|name| name == "opinion.preview"),
            "Opinion unavailable"
        );
        let parent = detail.task.opinion_of.context("Missing opinion parent")?;
        let backend = detail.backend.context("Missing backend")?;
        let mut agents = self
            .agents()?
            .into_iter()
            .filter(|agent| agent.backend == backend && agent.reason.is_none());
        let agent = agents.next().context("Executor unavailable")?;
        ensure!(agents.next().is_none(), "Ambiguous executor");
        Ok((
            wire::OpinionPreview {
                project_id: self.project.project_id.clone(),
                task_id: id.into(),
                opinion_of: parent,
                expected_revision: detail.task.revision,
                rules_revision: self.rules()?.rules_revision,
            },
            agent,
        ))
    }

    pub fn preview_opinion(&mut self, id: &str, revision: u64) -> Result<wire::OpinionPlan> {
        self.require_launch_policy()?;
        self.proposal = None;
        self.opinion_launch = None;
        ensure!(self.pending.is_none(), "Reconcile first");
        let (request, agent) = self.opinion_target(id)?;
        ensure!(request.expected_revision.0 == revision, "Task changed");
        let plan = self
            .connection
            .client
            .call(request.clone())
            .map_err(failure)?;
        verify_opinion(&request, &agent, &plan)?;
        self.check(Feature::Handoff)?;
        self.opinion_launch = Some((request, plan.clone()));
        Ok(plan)
    }

    pub fn start_opinion(&mut self, preview_id: &str) -> Result<String> {
        self.require_launch_policy()?;
        let (prior, plan) = self.opinion_launch.take().context("Preview required")?;
        ensure!(
            self.pending.is_none() && plan.preview_id == preview_id,
            "Preview changed"
        );
        let (fresh, agent) = self.opinion_target(&prior.task_id)?;
        verify_opinion(&fresh, &agent, &plan)?;
        let command = wire::OpinionStart::new(prior, &plan, OperationId(Uuid::new_v4()))
            .map_err(|_| anyhow::anyhow!("Opinion unavailable"))?;
        self.register(Write::Start(command.clone()))?;
        self.check(Feature::Handoff)?;
        let result = self.connection.client.call(command);
        if result.as_ref().is_err_and(rejected) {
            self.finish()?;
        }
        self.verify_result(result.map_err(failure)?)
    }

    pub fn unresolved(&self) -> Option<Uuid> {
        self.pending.as_ref().map(Write::id)
    }
    pub fn confirm(&mut self, preview_id: &str) -> Result<String> {
        let (request, plan) = self.proposal.take().context("Preview required")?;
        ensure!(
            self.pending.is_none() && plan.preview_id == preview_id,
            "Preview changed"
        );
        ensure!(
            self.eligible(&request)? == plan.execution.workspace,
            "Workspace changed"
        );
        let assign = request.action == "tasks.assign";
        self.verify(
            &plan.execution,
            &request.options,
            plan.rules_revision.0,
            if assign {
                Checks::Project
            } else {
                Checks::Opinion
            },
        )?;
        self.check(Feature::Handoff)?;
        let operation = OperationId(Uuid::new_v4());
        let result = if assign {
            let command = wire::Assign::new(request, &plan, operation)
                .map_err(|_| anyhow::anyhow!("Assignment unavailable"))?;
            self.register(Write::Assign(command.clone()))?;
            self.connection.client.call(command)
        } else {
            let command = wire::SecondOpinion::new(request, &plan, operation)
                .map_err(|_| anyhow::anyhow!("Second opinion unavailable"))?;
            self.register(Write::Opinion(command.clone()))?;
            self.connection.client.call(command)
        };
        if result.as_ref().is_err_and(rejected) {
            self.finish()?;
        }
        self.verify_result(result.map_err(failure)?)
    }
    fn verify_result(&mut self, receipt: Receipt) -> Result<String> {
        let card = self.task(&receipt.task.task_id)?;
        ensure!(
            (matches!(self.pending, Some(Write::Start(_))) == receipt.active.is_some())
                && card.task.opinion_of == receipt.task.opinion_of
                && card.task.revision.0 >= receipt.task.revision.0,
            "Receipt mismatch"
        );
        self.finish()?;
        Ok(receipt.task.task_id)
    }
    pub fn recover(&mut self) -> Result<String> {
        self.refresh(Feature::Handoff)?;
        let client = &mut self.connection.client;
        let receipt = match &self.pending {
            Some(Write::Assign(command)) => client.recover_assign(command),
            Some(Write::Opinion(command)) => client.recover_second_opinion(command),
            Some(Write::Start(command)) => {
                use hub_protocol::Method;
                let receipt = client
                    .call(hub_protocol::OperationGet {
                        project_id: self.project.project_id.clone(),
                        operation_id: command.operation_id.clone(),
                    })
                    .map_err(failure)?;
                command
                    .check(&receipt)
                    .map_err(|_| anyhow::anyhow!("Opinion receipt mismatch"))?;
                Ok(receipt)
            }
            _ => bail!("Missing handoff operation"),
        }
        .map_err(failure)?;
        self.verify_result(receipt)
    }
    pub fn reconnect(&mut self, root: &std::path::Path, valid: Arc<AtomicBool>) -> Result<()> {
        self.opinion_launch = None;
        self.proposal = None;
        self.endpoint.validate()?;
        ensure!(
            self.root == root && self.directory.matches(root) && valid.load(Ordering::Acquire),
            "Project changed"
        );
        let mut fresh = Self::open(
            self.endpoint.clone(),
            &self.root,
            valid,
            self.feature,
            self.git,
        )?;
        ensure!(
            self.directory.matches(&fresh.root)
                && self.project.canonical_root == fresh.project.canonical_root,
            "Project changed"
        );
        let project = fresh.project.project_id.clone();
        fresh.pending = self.pending.take();
        fresh.receipts = self.receipts.clone();
        if let Some(command) = &mut fresh.pending {
            command.rebind(project);
        }
        *self = fresh;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    fn example<T: serde::de::DeserializeOwned>(id: &str, field: &str) -> Result<T> {
        for line in
            include_str!("../../../../ferron/tests/fixtures/agent-hub/g06/examples.jsonl").lines()
        {
            let frame: serde_json::Value = serde_json::from_str(line)?;
            if frame.get("id").and_then(|value| value.as_str()) == Some(id)
                && let Some(data) = frame.get(field)
            {
                return Ok(serde_json::from_value(data.clone())?);
            }
        }
        anyhow::bail!("Missing example")
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn lost_collaboration_commands_require_same_profile_directory_and_target() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        for path in [home.path(), other.path()] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
        let root = home.path().join("shop");
        let sibling = other.path().join("shop");
        std::fs::create_dir(&root)?;
        std::fs::create_dir(&sibling)?;
        let renewed = Endpoint::isolated("test", home.path())?;
        let foreign = Endpoint::isolated("test", other.path())?;
        let directory = renewed.guard(&root)?;
        for (id, command) in [
            ("2", Write::Assign(example("2", "params")?)),
            ("4", Write::Opinion(example("4", "params")?)),
            ("6", Write::Save(example("6", "params")?)),
            ("8", Write::Delete(example("8", "params")?)),
        ] {
            let item = Outstanding {
                endpoint: Endpoint::isolated("test", home.path())?,
                directory: renewed.guard(&root)?,
                root: root.clone(),
                command,
            };
            let target = item.command.target();
            assert!(item.matches(&renewed, &directory, &root, target));
            assert!(!item.matches(&foreign, &directory, &root, target));
            assert!(!item.matches(&renewed, &renewed.guard(&sibling)?, &sibling, target));
            assert!(!item.matches(&renewed, &directory, &root, (target.0, "other")));
            let mut rebound = item.command.clone();
            rebound.rebind(hub_protocol::ProjectId("new".into()));
            assert_eq!(item.command.id(), rebound.id());
            if target.0 == Feature::Templates {
                let mut change: wire::Change = example(id, "result")?;
                item.command.verify_change(&change)?;
                change.operation_id = OperationId(Uuid::new_v4());
                assert!(item.command.verify_change(&change).is_err());
            }
        }
        Ok(())
    }
    #[test]
    fn template_material_cannot_cross_sessions() {
        let origin = Uuid::new_v4();
        let item = Scoped {
            scope: origin,
            value: "same title and revision",
        };
        assert!(item.check(origin).is_ok());
        assert!(item.check(Uuid::new_v4()).is_err());
    }
    #[test]
    fn quota_requires_explicit_signal_for_current_backend() -> Result<()> {
        for reason in [
            "quota_exhausted",
            "max_tokens",
            "limit_exceeded",
            "capacity",
        ] {
            let agent: AgentInfo = serde_json::from_value(
                serde_json::json!({"backend":"codex","state":"unavailable","reason":reason}),
            )?;
            let agents = [agent];
            assert_eq!(
                exhausted_backend(Some("codex"), &agents).is_some(),
                reason == "quota_exhausted"
            );
            assert!(exhausted_backend(Some("other"), &agents).is_none());
        }
        Ok(())
    }

    #[test]
    fn effective_model_must_still_match() {
        assert!(same_model(None, Some("M1"), Some("M1")));
        assert!(!same_model(None, Some("M2"), Some("M1")));
        assert!(!same_model(None, None, Some("M1")));
        assert!(same_model(Some("M1"), Some("M2"), Some("M1")));
    }
    #[test]
    fn templates_do_not_disable_project_checks_and_opinions_never_run_them() {
        let mut rules = Rules {
            project_id: hub_protocol::ProjectId("p".into()),
            rules_revision: Counter(1),
            enabled: true,
            text: String::new(),
            isolate_new_tasks: false,
            git: None,
            workflow: None,
        };
        assert!(validate_checks(&rules, &[], Checks::Template(true)).is_err());
        assert!(validate_checks(&rules, &[], Checks::Template(false)).is_ok());
        rules.workflow = Some(serde_json::json!({"command":"check"}));
        let checks = ["check".into()];
        assert!(project_checks_match(&rules, &checks));
        assert!(!project_checks_match(&rules, &[]));
        assert!(!project_checks_match(&rules, &["check ".into()]));
        assert!(!project_checks_match(
            &rules,
            &["check".into(), "extra".into()]
        ));
        for required in [true, false] {
            assert!(validate_checks(&rules, &checks, Checks::Template(required)).is_ok());
            assert!(validate_checks(&rules, &[], Checks::Template(required)).is_err());
        }
        assert!(validate_checks(&rules, &[], Checks::Opinion).is_ok());
        assert!(validate_checks(&rules, &checks, Checks::Opinion).is_err());
        rules.isolate_new_tasks = true;
        assert!(validate_checks(&rules, &checks, Checks::Template(false)).is_err());
    }
    #[test]
    fn permission_groups_are_independent() {
        assert_eq!(
            Feature::Chat.actions(true),
            [
                "tasks.read",
                "tasks.write",
                "interactions",
                "git.prepare",
                "acp"
            ]
        );
        assert_eq!(
            Feature::Handoff.actions(true),
            ["tasks.read", "tasks.write", "git.prepare", "handoff"]
        );
        assert_eq!(
            Feature::Chat.actions(false),
            ["tasks.read", "tasks.write", "interactions", "acp"]
        );
        assert_eq!(
            Feature::Handoff.actions(false),
            ["tasks.read", "tasks.write", "handoff"]
        );
        assert_eq!(
            Feature::Templates.actions(false),
            ["tasks.read", "tasks.write", "templates"]
        );
    }
}

#[test]
fn opinion_requires_current_executor_and_unmodified_temporary_plan() -> Result<()> {
    use serde_json::json;
    let cli = if cfg!(windows) {
        "C:/local/mock.exe"
    } else {
        "/local/mock"
    };
    let request: wire::OpinionPreview = serde_json::from_value(json!({
        "project_id":"p","task_id":"2","opinion_of":"1","expected_revision":"1","rules_revision":"2"
    }))?;
    let mut agent: AgentInfo =
        serde_json::from_value(json!({"backend":"claude","state":"available","cli":cli}))?;
    let mut plan: wire::OpinionPlan = serde_json::from_value(json!({
        "project_id":"p","task_id":"2","opinion_of":"1","revision":"1","rules_revision":"2",
        "preview_id":format!("opinion.preview:{}",Uuid::new_v4()),"prompt":"review","backend":"claude",
        "prompt_sha256":hub_protocol::context::text_hash("review"),
        "execution":{"agent":"claude","cli":cli,"policy":"configured","approval":"provider","network":false,
          "checks":[],"workspace":"temporary","source_writable":false},
        "limitations":["offline"],"allowed_actions":["opinion.start"]
    }))?;
    verify_opinion(&request, &agent, &plan)?;
    for (field, value) in [
        ("network", json!(true)),
        ("source_writable", json!(true)),
        ("workspace", json!("shared")),
        ("checks", json!(["test"])),
        ("cli", json!("other")),
    ] {
        let mut changed = serde_json::to_value(&plan)?;
        changed["execution"][field] = value;
        assert!(verify_opinion(&request, &agent, &serde_json::from_value(changed)?).is_err());
    }
    agent.reason = Some("card_only".into());
    assert!(verify_opinion(&request, &agent, &plan).is_err());
    agent.reason = None;
    plan.prompt.push('!');
    assert!(verify_opinion(&request, &agent, &plan).is_err());
    plan.prompt.pop();
    plan.execution.cli = "relative".into();
    agent.cli = Some("relative".into());
    assert!(verify_opinion(&request, &agent, &plan).is_err());
    Ok(())
}
