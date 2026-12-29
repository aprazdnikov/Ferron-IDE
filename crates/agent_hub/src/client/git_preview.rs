use super::connection::{Connection, Endpoint, restricted_execution};
use super::ssh::Location as Directory;
use anyhow::{Context, Result, bail, ensure};
use hub_client::Error;
use hub_protocol::{
    AccessRequest, AccessState, AccessStatus, Kind, OperationId, PreparedCheckout, Resolve,
    Resolved,
    git::{Lookup, Mode, Outcome, Plan, Prepare, Preview, State, Status},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub const MISSING_POLICY: &str = "Launch and queue are blocked. Hub must report the effective agent permissions. Task cards remain available.";
pub const UNSUPPORTED_WORKFLOW: &str = "This Hub cannot run a Workflow check on this platform. Launch is blocked. The check will not be skipped.";

pub(super) fn effective_context(hello: &hub_protocol::Welcome) -> bool {
    hello.version == "1.9"
        && [
            "context",
            "context.snapshot",
            "context.confirm",
            "context.effective",
            "agents.select",
            "tasks.read",
            "tasks.write",
        ]
        .iter()
        .all(|cap| hello.capabilities.iter().any(|name| name == cap))
}

fn consent_digest(
    query: &ContextPreview,
    plan: &ContextPlan,
    queue: bool,
    profile: Option<&RuleProfile>,
) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    Ok(Sha256::digest(serde_json::to_vec(&(query, plan, queue, profile))?).into())
}

#[derive(Clone, Copy)]
struct Reviewed {
    issued: Instant,
    digest: [u8; 32],
}

impl Reviewed {
    fn matches(self, digest: [u8; 32]) -> bool {
        self.issued.elapsed() < Duration::from_secs(300) && self.digest == digest
    }
}

fn consume_consent(
    reviewed: &mut Option<Reviewed>,
    query: &ContextPreview,
    plan: &ContextPlan,
    queue: bool,
    profile: Option<&RuleProfile>,
) -> Result<Instant> {
    let saved = reviewed.take().context("Review the launch plan again")?;
    ensure!(
        saved.matches(consent_digest(query, plan, queue, profile)?),
        "Launch plan changed"
    );
    Ok(saved.issued)
}

#[cfg(test)]
pub(super) fn working_hello() -> hub_protocol::Welcome {
    // Hub 1.6.0 system.hello in an offline Linux profile without nested bwrap.
    let mut capabilities = [
        "tasks.read",
        "tasks.write",
        "messages",
        "interactions",
        "automation.read",
        "automation.publish",
        "automation.pages",
        "automation.receipt",
        "templates.receipt",
        "access.session",
        "teams",
        "repositories",
        "templates",
        "handoff",
        "acp",
        "review",
        "agents.select",
        "review.checkout",
        "context.profile",
        "context.followup",
        "acp.history",
        "git.context",
        "git.prepare",
        "context.confirm",
        "context.snapshot",
        "context.enqueue",
        "context",
        "context.effective",
    ]
    .map(String::from)
    .to_vec();
    capabilities.push(format!("local.profile.{}", "a".repeat(64)));
    hub_protocol::Welcome {
        version: "1.9".into(),
        app_version: "1.6.0".into(),
        capabilities,
        limits: hub_protocol::Limits {
            frame_bytes: 1048576,
            prompt_bytes: 16384,
            title_bytes: 256,
        },
    }
}

#[test]
fn working_launch_requires_all_policy_capabilities() {
    let hello = working_hello();
    assert!(effective_context(&hello));
    for name in [
        "context.effective",
        "agents.select",
        "context.snapshot",
        "context.confirm",
        "context",
        "tasks.read",
        "tasks.write",
    ] {
        let mut old = hello.clone();
        old.capabilities.retain(|cap| cap != name);
        assert!(!effective_context(&old), "{name}");
    }
    let mut old = hello;
    old.version = "1.8".into();
    assert!(!effective_context(&old));
}

#[test]
fn only_the_reviewed_plan_can_reach_dispatch_once() -> Result<()> {
    use serde_json::{Value, json};
    let mut frames = include_str!("../../../../ferron/tests/fixtures/agent-hub/v1/context.jsonl")
        .lines()
        .skip(2)
        .map(serde_json::from_str::<Value>);
    let mut query: ContextPreview =
        serde_json::from_value(frames.next().context("preview")??["params"].clone())?;
    let mut plan: ContextPlan =
        serde_json::from_value(frames.next().context("plan")??["result"].clone())?;
    query.options.mode = None;
    plan.context.options.mode = None;
    plan.plan.policy = "configured".into();
    plan.plan.preview_id = "context:confirm:cli:reviewed".into();
    plan.context.warnings.retain(|name| name != "preview_only");
    plan.context.rules.workflow = Some(json!({"command":"cargo test"}));
    plan.context.verification =
        json!({"checks":["cargo test"],"mode":"configured","reviewer":null});
    for (agent, mode, approval) in [
        ("pi", "max", "default"),
        ("pi", "max", "yolo"),
        ("codex", "workspace-write/on-request", "on-request"),
        ("claude", "plan", "plan"),
        ("qwen", "auto-edit", "auto-edit"),
        ("opencode", "build", "provider"),
        ("hermes", "dont_ask", "dont_ask"),
        ("hermes", "yolo", "yolo"),
    ] {
        query.agent = agent.into();
        plan.plan.agent = agent.into();
        plan.context.access = json!({"profile":"configured","approval":"provider","cli":"/test/agent","mode":mode,"network":true,"effective":{"mode":mode,"approval":approval,"network":true,"source_writable":true,"effort":null}});
        assert!(hub_protocol::effective::matches_plan(
            &serde_json::to_value(&plan)?
        ));
        for queue in [true, false] {
            let (action, method) = if queue {
                ("queue.enqueue", ConfirmMethod::Enqueue)
            } else {
                ("tasks.start", ConfirmMethod::Start)
            };
            plan.plan.allowed_actions = Some(vec![action.into()]);
            plan.context.confirmation = Some(hub_protocol::context::Confirmation {
                method,
                ttl_ms: 300_000,
                snapshot_sha256: query
                    .snapshot_hash_for(&plan, action)
                    .map_err(|_| anyhow::anyhow!("snapshot"))?,
            });
            let operation = OperationId(uuid::Uuid::new_v4());
            let confirm = |candidate: &ContextPlan| {
                if queue {
                    EnqueuePreview::new(query.clone())
                        .confirm(candidate, operation.clone())
                        .is_ok()
                } else {
                    ConfirmPreview {
                        preview: query.clone(),
                        confirm_method: method,
                    }
                    .confirm(candidate, operation.clone())
                    .is_ok()
                }
            };
            assert!(confirm(&plan), "{agent} {action}");
            let digest = consent_digest(&query, &plan, queue, None)?;
            let seal = Some(Reviewed {
                issued: Instant::now(),
                digest,
            });
            let mut expired = Some(Reviewed {
                issued: Instant::now()
                    .checked_sub(Duration::from_secs(301))
                    .context("clock")?,
                digest,
            });
            assert!(consume_consent(&mut expired, &query, &plan, queue, None).is_err());
            let mut reviewed = seal;
            consume_consent(&mut reviewed, &query, &plan, queue, None)?;
            assert!(consume_consent(&mut reviewed, &query, &plan, queue, None).is_err());
            let reject = |request: &ContextPreview, reply: &ContextPlan, enqueue| {
                let mut reviewed = seal;
                assert!(consume_consent(&mut reviewed, request, reply, enqueue, None).is_err());
                assert!(reviewed.is_none());
            };
            reject(&query, &plan, !queue);
            let mut altered = plan.clone();
            altered.context.verification["checks"] = json!(["cargo clean"]);
            assert!(!confirm(&altered));
            reject(&query, &altered, queue);
            let mut altered = plan.clone();
            altered.context.access["effective"]["approval"] = json!(if approval == "yolo" {
                "default"
            } else {
                "yolo"
            });
            reject(&query, &altered, queue);
            let mut altered = query.clone();
            altered.options.model = Some("different".into());
            reject(&altered, &plan, queue);
            let mut altered = query.clone();
            altered.target.mode = "isolated".into();
            reject(&altered, &plan, queue);
            let mut altered = query.clone();
            altered.agent = "other".into();
            reject(&altered, &plan, queue);
        }
    }
    Ok(())
}

pub const NO_SOURCE_PROTECTION: &str = "An isolated checkout alone does not protect the source. Launch blocked because Hub has not verified OS write protection for the agent and its descendants.";

fn guarded_checkout(advertised: bool, access: &serde_json::Value) -> bool {
    advertised
        && access["network"] == false
        && access["effective"]["network"] == false
        && access
            .get("source_protection")
            .and_then(serde_json::Value::as_str)
            == Some("os_readonly")
        && access
            .get("effective")
            .is_some_and(|value| value["source_writable"].as_bool() == Some(false))
}

#[test]
fn isolated_requires_both_os_guarantees_and_consistent_access() {
    let protected = serde_json::json!({"network":false,"source_protection":"os_readonly","effective":{"network":false,"source_writable":false}});
    for field in [
        "/network",
        "/effective/network",
        "/effective/source_writable",
    ] {
        let mut changed = protected.clone();
        if let Some(value) = changed.pointer_mut(field) {
            *value = serde_json::json!(true);
        }
        assert!(!guarded_checkout(true, &changed));
    }
    assert!(guarded_checkout(true, &protected));
    assert!(!guarded_checkout(false, &protected));
    for rejected in [
        serde_json::json!({"source_writable":false}),
        serde_json::json!({"source_protection":"os_readonly","effective":{"source_writable":true}}),
        serde_json::json!({"source_protection":"other","effective":{"source_writable":false}}),
        serde_json::json!({"source_protection":"os_readonly"}),
    ] {
        assert!(!guarded_checkout(true, &rejected));
    }
}

#[derive(Debug)]
pub struct CheckoutUnavailable;
impl std::fmt::Display for CheckoutUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Checkout unavailable")
    }
}
impl std::error::Error for CheckoutUnavailable {}

#[derive(Debug)]
pub struct UnknownReceipt;
impl std::fmt::Display for UnknownReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Receipt outcome unknown")
    }
}

#[derive(Debug)]
pub struct Evicted;

impl std::fmt::Display for Evicted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Result no longer available")
    }
}

#[derive(Debug)]
pub struct AccessRefused;
impl std::fmt::Display for AccessRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Git access denied")
    }
}
impl std::error::Error for AccessRefused {}

#[derive(Debug)]
struct AccessReset;
impl std::fmt::Display for AccessReset {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Git access required")
    }
}

pub fn needs_access(error: &anyhow::Error) -> bool {
    error.is::<AccessReset>() || error.is::<std::io::Error>()
}

pub(super) fn failure(error: Error) -> anyhow::Error {
    let reset = match &error {
        Error::Remote(remote) => matches!(
            remote.data.kind,
            Kind::AccessDenied | Kind::WrongProject | Kind::Expired
        ),
        Error::Protocol(_) => true,
        Error::Io(_) => false,
    };
    let failure = match error {
        Error::Remote(remote) => {
            let error = anyhow::anyhow!(
                "Hub {:?} {}",
                remote.data.kind,
                remote.data.reason.as_deref().unwrap_or_default()
            );
            if remote.data.kind == Kind::AccessDenied {
                error.context(AccessRefused)
            } else if remote.data.reason.as_deref() == Some("result_evicted") {
                error.context(Evicted)
            } else if remote.data.kind == Kind::OutcomeUnknown {
                error.context(UnknownReceipt)
            } else {
                error
            }
        }
        Error::Protocol(kind) => anyhow::anyhow!("IPC {kind:?}"),
        Error::Io(error) => error.into(),
    };
    if reset {
        failure.context(AccessReset)
    } else {
        failure
    }
}

#[derive(Clone)]
struct ExistingTask {
    task_id: String,
    agent: String,
    options: hub_protocol::TaskOptions,
    mode: Option<Mode>,
}

pub struct Stand {
    existing: Option<ExistingTask>,
    agents: Vec<hub_protocol::AgentInfo>,
    unavailable: Vec<(String, &'static str)>,
    selected: Option<hub_protocol::AgentInfo>,
    explicit_model: bool,
    git_access: bool,
    creation: Option<git::SelectedCreate>,
    checkout: Option<crate::review::transfer::RegisteredCopy>,
    endpoint: Endpoint,
    directory: Directory,
    profile: Directory,
    connection: Connection,
    project: Resolved,
    binding: String,
    reviewed: Option<Reviewed>,
    lost_prepare: Option<std::io::ErrorKind>,
}

pub struct Review {
    query: Preview,
    plan: Plan,
    issued: Instant,
}

impl Review {
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn can_prepare(&self) -> bool {
        self.plan.mode == Mode::Isolated
            && self.plan.allowed_actions == ["git.prepare"]
            && self.issued.elapsed() < Duration::from_secs(300)
    }
}

impl Stand {
    pub fn request(home: &Path, operation_id: OperationId, pending: impl FnOnce()) -> Result<Self> {
        ensure!(
            home.is_absolute() && home.canonicalize()? == home,
            "Invalid profile"
        );
        let profile = Directory::capture(home)?;
        let traced = home.join("trace");
        let fixture = if std::env::var_os("FERRON_TEST_GIT_TRACE").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            ensure!(
                home.join("git-stand").is_file(),
                "Missing Git fixture marker"
            );
            &traced
        } else {
            home
        };
        let endpoint = Endpoint::isolated("git-stand", fixture)?;
        let root = home.join("repo");
        Self::authorize(endpoint, profile, &root, operation_id, true, pending)
    }
    pub fn request_working(
        endpoint: Endpoint,
        home: &Path,
        root: &Path,
        operation_id: OperationId,
        git_access: bool,
    ) -> Result<Self> {
        ensure!(endpoint.is_working(), "Wrong profile");
        Self::authorize(
            endpoint.clone(),
            endpoint.profile_guard(home)?,
            root,
            operation_id,
            git_access,
            || {},
        )
    }
    fn authorize(
        endpoint: Endpoint,
        profile: Directory,
        root: &Path,
        operation_id: OperationId,
        git_access: bool,
        pending: impl FnOnce(),
    ) -> Result<Self> {
        let directory = endpoint.guard(root)?;
        let root = root.to_str().context("Non-UTF8 fixture")?.to_owned();
        let mut connection = if endpoint.is_working() {
            endpoint.connect_configured()?
        } else {
            endpoint.connect_git_test()?
        };
        let native = super::connection::NativeExecution::from_welcome(connection.welcome());
        ensure!(
            !restricted_execution(connection.welcome())
                || if git_access {
                    native.shared || native.isolated
                } else {
                    native.workspace
                },
            "Execution unavailable"
        );
        let mut actions = vec!["tasks.read".into(), "tasks.write".into()];
        if git_access {
            ensure!(
                !endpoint.is_working() || connection.configured_git(),
                "Git unavailable"
            );
            actions.push("git.prepare".into());
        }
        let request = connection
            .request_extension_access(AccessRequest {
                root: root.clone(),
                operation_id,
                actions: actions.clone(),
            })
            .map_err(failure)?;
        let _pending = connection.pending(&request.request_id, &actions)?;
        let client = &mut connection.client;
        pending();
        let deadline = request
            .deadline
            .as_deref()
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()?;
        let grant = loop {
            ensure!(
                deadline.is_none_or(|end| chrono::DateTime::<chrono::Utc>::from(
                    std::time::SystemTime::now()
                ) < end)
                    && directory.matches(Path::new(&root)),
                "Access expired or root replaced"
            );
            std::thread::sleep(Duration::from_millis(100));
            let grant = client
                .call(AccessStatus {
                    request_id: request.request_id.clone(),
                })
                .map_err(failure)?;
            match grant.state {
                AccessState::Pending => continue,
                AccessState::Granted if grant.actions == actions => break grant,
                _ => return Err(AccessRefused.into()),
            }
        };
        ensure!(directory.matches(Path::new(&root)), "Root replaced");
        let project = client
            .call(Resolve { root: root.clone() })
            .map_err(failure)?;
        ensure!(
            project.confirmed
                && super::agent_hub::matches_root(&project.canonical_root, &root)
                && super::agent_hub::matches_root(&project.actual_root, &root)
                && grant.project_id.as_ref() == Some(&project.project_id),
            "Wrong project"
        );
        client
            .subscribe(project.project_id.clone())
            .map_err(failure)?;
        let (agents, unavailable) = if endpoint.is_working() {
            execution_offers(
                agent_list(&mut connection, &project)?,
                restricted_execution(connection.welcome()),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        Ok(Self {
            agents,
            unavailable,
            selected: None,
            explicit_model: false,
            git_access,
            existing: None,
            creation: None,
            checkout: None,
            endpoint,
            profile,
            directory,
            connection,
            project,
            reviewed: None,
            lost_prepare: None,
            binding: grant.binding_id.context("Missing Git binding")?,
        })
    }

    pub fn unavailable_agents(&self) -> &[(String, &'static str)] {
        &self.unavailable
    }
    pub fn agents(&self) -> &[hub_protocol::AgentInfo] {
        &self.agents
    }
    pub fn working(&self) -> bool {
        self.endpoint.is_working()
    }
    pub fn selected(&self) -> Option<&hub_protocol::AgentInfo> {
        self.selected.as_ref()
    }
    pub fn launch_restriction(&self, rules: &Rules) -> Option<&'static str> {
        if self.working() && !effective_context(self.connection.welcome()) {
            Some(MISSING_POLICY)
        } else if self.working()
            && restricted_execution(self.connection.welcome())
            && rules.workflow.is_some()
        {
            Some(UNSUPPORTED_WORKFLOW)
        } else {
            None
        }
    }

    pub fn source_protected(&self) -> bool {
        let welcome = self.connection.welcome();
        !self.endpoint.is_remote()
            && welcome.version == "1.9"
            && ["context.isolated.source_readonly", "context.effective"]
                .iter()
                .all(|cap| welcome.capabilities.iter().any(|name| name == cap))
    }

    fn verify_boundary(&self, query: &ContextPreview, plan: &ContextPlan) -> Result<()> {
        let target = &plan.context.target.target;
        ensure!(
            query.target.base == target.base
                && query.target.mode == target.mode
                && query.target.repository_id == target.repository_id,
            "Target changed"
        );
        if self.working() {
            if let Some(reason) = self.launch_restriction(&plan.context.rules) {
                bail!(reason);
            }
            ensure!(
                hub_protocol::effective::matches_plan(&serde_json::to_value(plan)?),
                "Invalid effective policy"
            );
            let mode = self.task_owner(&query.task_id)?.2;
            ensure!(
                match mode {
                    Some(mode) => target.base == "prepared" && target.mode == mode_name(mode),
                    None => target.base == "workspace" && target.mode == "shared",
                },
                "Task destination changed"
            );
        }
        if target.mode == "isolated" {
            ensure!(
                target.base == "prepared"
                    && guarded_checkout(self.source_protected(), &plan.context.access),
                NO_SOURCE_PROTECTION
            );
        }
        Ok(())
    }

    pub fn supports_mode(&self, mode: Option<Mode>) -> bool {
        !restricted_execution(self.connection.welcome())
            || super::connection::NativeExecution::from_welcome(self.connection.welcome())
                .allows(mode)
    }

    pub fn git_access(&self) -> bool {
        self.git_access
    }
    pub fn root(&self) -> &str {
        &self.project.actual_root
    }

    pub fn selected_model(&self) -> Option<&str> {
        if let Some(existing) = &self.existing {
            return existing.options.model.as_deref();
        }
        self.selected()
            .filter(|_| self.explicit_model)?
            .model
            .as_deref()
    }
    pub fn explicit_model(&self) -> bool {
        self.explicit_model
    }
    pub fn choose(&mut self, index: usize, explicit_model: bool) -> Result<()> {
        self.reviewed = None;
        ensure!(
            self.creation.is_none() && self.existing.is_none(),
            "Task already submitted"
        );
        let selected = self.agents.get(index).context("Unknown agent")?.clone();
        if explicit_model {
            let mut options = default_options();
            options.model = Some(selected.model.clone().context("Unknown model")?);
            ensure!(selected.supports_options(&options), "Unsupported model");
        }
        self.explicit_model = explicit_model;
        self.selected = Some(selected);
        Ok(())
    }
    pub fn can_enqueue(&self) -> bool {
        !restricted_execution(self.connection.welcome())
            && self
                .connection
                .welcome()
                .capabilities
                .iter()
                .any(|c| c == "context.enqueue")
    }
    pub fn replace_remote(&mut self, endpoint: Endpoint) -> Result<()> {
        ensure!(
            endpoint.is_remote()
                && self.endpoint.same_profile(&endpoint)
                && endpoint
                    .guard(Path::new(&self.project.actual_root))?
                    .same_directory(&self.directory),
            "SSH endpoint changed"
        );
        self.endpoint = endpoint;
        Ok(())
    }

    pub fn matches_project(&self, home: &Path, project: &Resolved) -> bool {
        self.matches_checkout(home) && recovery_project(&self.directory, project)
    }

    fn matches_checkout(&self, home: &Path) -> bool {
        self.profile.matches(home) && self.directory.matches(Path::new(&self.project.actual_root))
    }

    fn check(&self) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.directory.matches(Path::new(&self.project.actual_root)),
            "Root replaced"
        );
        Ok(())
    }

    pub fn preview(
        &mut self,
        task_id: String,
        rules_revision: hub_protocol::Counter,
        branch: String,
    ) -> Result<Review> {
        self.check()?;
        let prepared = self.supports_prepared();
        let client = &mut self.connection.client;
        let view = client.view().context("Subscription required")?;
        let card = view
            .tasks
            .iter()
            .find(|card| card.task_id == task_id && !card.archived)
            .context("Draft unavailable")?;
        ensure!(
            !view.active.iter().any(|entry| entry.task_id == task_id)
                && !view.queue.iter().any(|entry| entry.task_id == task_id)
                && !view.results.iter().any(|entry| entry.task_id == task_id),
            "Task is not idle"
        );
        if prepared {
            ensure!(
                card.allowed_actions
                    .iter()
                    .any(|name| name == "git.preview"),
                "Git preview unavailable"
            );
        }
        let query = Preview {
            project_id: self.project.project_id.clone(),
            task_id,
            expected_revision: card.revision,
            rules_revision,
            branch,
        };
        let issued = Instant::now();
        let plan = client.call(query.clone()).map_err(failure)?;
        ensure!(
            self.supports_mode(Some(plan.mode))
                && plan.repository_id == self.project.repository_id
                && super::agent_hub::matches_root(&plan.actual_root, &self.project.actual_root),
            "Wrong Git repository"
        );
        Ok(Review {
            query,
            plan,
            issued,
        })
    }

    pub fn confirm(&mut self, review: Review, operation_id: OperationId) -> Result<Prepare> {
        self.check()?;
        ensure!(
            self.supports_mode(Some(review.plan.mode))
                && (review.can_prepare()
                    || (self.supports_prepared()
                        && review.plan.mode == Mode::Shared
                        && review.plan.allowed_actions == ["git.prepare"]
                        && review.issued.elapsed() < Duration::from_secs(300)))
                && review.plan.project_id == self.project.project_id,
            "New isolated review required"
        );
        let request = review
            .query
            .confirm(&review.plan, operation_id)
            .map_err(Error::Protocol)
            .map_err(failure)?;
        // Keep the original UUID and body even if the owner disconnects after accepting the write.
        #[cfg(feature = "git-ipc-test")]
        eprintln!("{}", serde_json::to_string(&request)?);
        if self.working() {
            super::journal::Store::open(
                &self.endpoint,
                Path::new(self.root()),
                self.connection.welcome(),
            )?
            .begin(&super::journal::Record::prepare(&request))?;
        }
        match self.connection.client.call(request.clone()) {
            Ok(_) | Err(Error::Protocol(_)) => (),
            Err(Error::Io(error)) => self.lost_prepare = Some(error.kind()),
            Err(Error::Remote(remote)) if remote.data.kind == Kind::OutcomeUnknown => (),
            Err(error) => {
                let error = write_failure(error);
                if self.working() && error.is::<RefreshRequired>() {
                    super::journal::Store::open(
                        &self.endpoint,
                        Path::new(self.root()),
                        self.connection.welcome(),
                    )?
                    .finish(request.operation_id.0)?;
                }
                return Err(error);
            }
        }
        Ok(request)
    }

    pub fn revoke(&mut self, operation_id: OperationId) -> Result<()> {
        self.check()?;
        self.connection
            .client
            .call(hub_protocol::Revoke {
                project_id: self.project.project_id.clone(),
                operation_id,
                binding_id: self.binding.clone(),
            })
            .map_err(failure)?;
        ensure!(
            self.connection.client.view().is_none(),
            "Revoked view retained"
        );
        Ok(())
    }

    pub fn verify_missing(&mut self, operation_id: OperationId) -> Result<()> {
        self.check()?;
        let client = &mut self.connection.client;
        let result = client.call(Status {
            project_id: self.project.project_id.clone(),
            operation_id,
        });
        match result {
            Err(Error::Remote(remote)) if remote.data.kind == Kind::OutcomeUnknown => {
                ensure!(client.view().is_none(), "Invalidated view retained");
                eprintln!(
                    "outcome_unknown {:?}. New subscription required",
                    remote.data.reason
                );
                Ok(())
            }
            Err(error) => Err(failure(error)),
            Ok(_) => bail!("Unexpected status for missing operation"),
        }
    }

    pub fn reauthorize(
        &mut self,
        home: &Path,
        request: &Prepare,
        access: OperationId,
        pending: impl FnOnce(),
    ) -> Result<Prepare> {
        ensure!(self.matches_checkout(home), "Profile or root replaced");
        ensure!(
            request.project_id == self.project.project_id && access != request.operation_id,
            "Wrong recovery scope"
        );
        self.renew(home, access, pending)?;
        let mut lookup = request.clone();
        lookup.project_id = self.project.project_id.clone();
        Ok(lookup)
    }

    pub fn renew(
        &mut self,
        home: &Path,
        access: OperationId,
        pending: impl FnOnce(),
    ) -> Result<()> {
        ensure!(self.matches_checkout(home), "Profile or root replaced");
        let mut replacement = Self::authorize(
            self.endpoint.clone(),
            self.profile.clone(),
            Path::new(&self.project.actual_root),
            access,
            self.git_access,
            pending,
        )?;
        replacement.checkout = self.checkout.clone();
        replacement.explicit_model = self.explicit_model;
        replacement.selected = self.selected.clone();
        replacement.existing = self.existing.clone();
        replacement.creation = self.creation.clone();
        if let Some(command) = &mut replacement.creation {
            command.project_id = replacement.project.project_id.clone();
        }
        ensure!(
            self.profile.matches(home)
                && self
                    .directory
                    .matches(Path::new(&replacement.project.actual_root)),
            "Root changed during grant"
        );
        *self = replacement;
        Ok(())
    }

    pub fn reconcile(&mut self, request: &Prepare) -> Result<Outcome> {
        if let Some(kind) = self.lost_prepare {
            return Err(std::io::Error::from(kind).into());
        }
        self.check()?;
        let client = &mut self.connection.client;
        let project_id = self.project.project_id.clone();
        let operation_id = request.operation_id.clone();
        ensure!(request.project_id == project_id, "Different project");
        if client.view().is_none() {
            client.subscribe(project_id.clone()).map_err(failure)?;
            eprintln!("Subscribed again before receipt lookup");
        }
        let accepted = client
            .call(Lookup {
                project_id: project_id.clone(),
                operation_id: operation_id.clone(),
            })
            .map_err(failure)?;
        let revision = request
            .expected_revision
            .0
            .checked_add(1)
            .context("Invalid revision")?;
        ensure!(
            accepted.task.task_id == request.task_id && accepted.task.revision.0 == revision,
            "Wrong historical receipt"
        );
        #[cfg(feature = "git-ipc-test")]
        eprintln!("{}", serde_json::to_string(&accepted)?);
        for _ in 0..100 {
            self.check()?;
            let reply = self
                .connection
                .client
                .call(Status {
                    project_id: project_id.clone(),
                    operation_id: operation_id.clone(),
                })
                .map_err(|error| {
                    if let Error::Remote(remote) = &error
                        && remote.data.reason.as_deref() == Some("result_evicted")
                    {
                        return failure(error).context("Git status result_evicted");
                    }
                    failure(error)
                })?;
            verify(request, &reply)?;
            if reply.state != State::Preparing {
                if self.working() {
                    super::journal::Store::open(
                        &self.endpoint,
                        Path::new(self.root()),
                        self.connection.welcome(),
                    )?
                    .finish(request.operation_id.0)?;
                }
                return Ok(reply);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("Preparation still pending")
    }
}

fn verify(request: &Prepare, status: &Outcome) -> Result<()> {
    let delta = if status.state == State::Preparing {
        1
    } else {
        2
    };
    ensure!(
        status.task_id == request.task_id
            && status.operation_id == request.operation_id
            && status.project_id == request.project_id
            && request.expected_revision.0.checked_add(delta) == Some(status.revision.0),
        "Wrong Git status"
    );
    if status.state == State::Ready {
        ensure!(
            status.prepared_sha.as_ref() == Some(&request.expected_sha)
                && status
                    .fetched_sha
                    .as_ref()
                    .is_none_or(|sha| sha == &request.expected_sha),
            "Unexpected Git SHA"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_protocol::{Counter, ProjectId};
    use uuid::Uuid;

    #[test]
    fn only_a_unique_attempt_can_prove_the_operation() -> Result<()> {
        let operation = OperationId(Uuid::new_v4());
        let mut attempt: hub_protocol::Attempt = serde_json::from_str(
            r#"{"run":1,"step":1,"state":"completed","task_id":"3","retry_of":null,"rework_of":null}"#,
        )?;
        let legacy = attempt.clone();
        assert!(unique_attempt(std::slice::from_ref(&legacy), "3", &operation)?.is_none());
        attempt.operation_id = Some(operation.clone());
        assert!(unique_attempt(std::slice::from_ref(&attempt), "3", &operation)?.is_some());
        assert!(unique_attempt(std::slice::from_ref(&attempt), "4", &operation).is_err());
        let mut foreign = attempt.clone();
        foreign.operation_id = Some(OperationId(Uuid::new_v4()));
        for state in [
            hub_protocol::RunState::Completed,
            hub_protocol::RunState::Interrupted,
        ] {
            foreign.state = state;
            let projection = std::slice::from_ref(&foreign);
            assert!(reconcile_attempt(projection, projection, "3", &operation, 1, true)?.is_none());
            assert!(reconcile_attempt(projection, projection, "3", &operation, 1, false).is_err());
            assert!(
                reconcile_attempt(
                    projection,
                    std::slice::from_ref(&attempt),
                    "3",
                    &operation,
                    1,
                    true
                )
                .is_err()
            );
            assert!(
                reconcile_attempt(
                    projection,
                    std::slice::from_ref(&legacy),
                    "3",
                    &operation,
                    1,
                    true
                )
                .is_err()
            );
        }
        assert!(unique_attempt(&[attempt.clone(), legacy], "3", &operation).is_err());
        assert!(unique_attempt(&[attempt.clone(), attempt], "3", &operation).is_err());
        Ok(())
    }

    #[test]
    fn ready_requires_exact_operation_revision_and_sha() -> Result<()> {
        let request = Prepare {
            project_id: ProjectId("project".into()),
            task_id: "draft".into(),
            expected_revision: Counter(2),
            rules_revision: Counter(1),
            branch: "review/head".into(),
            operation_id: OperationId(Uuid::new_v4()),
            preview_id: "review".into(),
            expected_sha: "a".repeat(40),
            confirmed: true,
        };
        let status = Outcome {
            project_id: request.project_id.clone(),
            task_id: request.task_id.clone(),
            operation_id: request.operation_id.clone(),
            revision: Counter(4),
            state: State::Ready,
            prepared_sha: Some(request.expected_sha.clone()),
            fetched_sha: None,
            reason: None,
        };
        verify(&request, &status)?;
        for changed in [
            Outcome {
                task_id: "another".into(),
                ..status.clone()
            },
            Outcome {
                project_id: ProjectId("other".into()),
                ..status.clone()
            },
            Outcome {
                operation_id: OperationId(Uuid::new_v4()),
                ..status.clone()
            },
            Outcome {
                revision: Counter(3),
                ..status.clone()
            },
            Outcome {
                fetched_sha: Some("b".repeat(40)),
                ..status.clone()
            },
            Outcome {
                prepared_sha: None,
                ..status
            },
        ] {
            assert!(verify(&request, &changed).is_err());
        }
        Ok(())
    }

    #[test]
    fn reason_is_optional_and_preserved() -> Result<()> {
        let data: hub_protocol::ErrorData = serde_json::from_str(r#"{"kind":"outcome_unknown"}"#)?;
        assert_eq!(data.reason, None);
        let missing: hub_protocol::RpcError = serde_json::from_str(
            r#"{"code":-32000,"message":"Missing","data":{"kind":"outcome_unknown"}}"#,
        )?;
        let unknown = failure(Error::Remote(missing));
        assert!(unknown.is::<UnknownReceipt>());
        assert!(!unknown.is::<Evicted>());
        let remote: hub_protocol::RpcError = serde_json::from_str(
            r#"{"code":-32000,"message":"Missing","data":{"kind":"outcome_unknown","reason":"result_evicted"}}"#,
        )?;
        let error = failure(Error::Remote(remote));
        assert!(error.is::<Evicted>());
        assert!(format!("{error:#}").contains("result_evicted"));
        Ok(())
    }
}

use hub_protocol::{
    GetTask, OperationGet, Receipt,
    context::{
        ConfirmMethod, ConfirmPreview, ContextPlan, ContextPreview, EnqueuePreview, ProfilePreview,
        RuleProfile, Rules, RulesQuery,
    },
    git,
};

impl Stand {
    pub fn supports_prepared(&self) -> bool {
        let hello = self.connection.welcome();
        self.connection.configured_context()
            || hello.version == "1.5"
                && [
                    "git.context",
                    "context",
                    "context.confirm",
                    "context.snapshot",
                    "context.enqueue",
                ]
                .iter()
                .all(|cap| hello.capabilities.iter().any(|name| name == cap))
    }

    pub fn rules(&mut self) -> Result<Rules> {
        self.check()?;
        ensure!(self.supports_prepared(), "IPC 1.5 required");
        let project_id = self.project.project_id.clone();
        let client = &mut self.connection.client;
        client.subscribe(project_id.clone()).map_err(failure)?;
        client.call(RulesQuery { project_id }).map_err(failure)
    }

    pub fn create(
        &mut self,
        title: String,
        prompt: String,
        mode: Option<Mode>,
        rules: &Rules,
        operation_id: OperationId,
    ) -> Result<Receipt> {
        let current = self.rules().context(RefreshRequired)?;
        if serde_json::to_value(&current)? != serde_json::to_value(rules)? {
            return Err(anyhow::anyhow!("Rules changed").context(RefreshRequired));
        }
        let project_id = current.project_id;
        if !self.supports_mode(mode)
            || mode.is_some() != self.git_access
            || mode.is_some() != rules.git.is_some()
        {
            return Err(anyhow::anyhow!("Incompatible rules").context(RefreshRequired));
        }
        let result = if self.working() {
            let (agent, options) = self.executor().context(RefreshRequired)?;
            let create = git::SelectedCreate {
                agent,
                options,
                project_id,
                operation_id: operation_id.clone(),
                title: title.clone(),
                prompt,
                git_mode: mode,
                rules_revision: rules.rules_revision,
            };
            create
                .validate()
                .map_err(Error::Protocol)
                .map_err(failure)
                .context(RefreshRequired)?;
            super::journal::Store::open(
                &self.endpoint,
                Path::new(self.root()),
                self.connection.welcome(),
            )
            .context(RefreshRequired)?
            .begin(&super::journal::Record::new(
                operation_id.0,
                if self.git_access {
                    super::journal::Action::GitCreate
                } else {
                    super::journal::Action::Create
                },
                &title,
                0,
            ))
            .context(RefreshRequired)?;
            self.creation = Some(create.clone());
            self.connection.client.call(create)
        } else {
            self.connection.client.call(git::Create {
                project_id,
                operation_id: operation_id.clone(),
                title: title.clone(),
                prompt,
                git_mode: mode.context("Missing Git mode")?,
                rules_revision: rules.rules_revision,
            })
        };
        let response = match result.map_err(write_failure) {
            Ok(response) => response,
            Err(error) => {
                if error.is::<RefreshRequired>()
                    && self
                        .creation
                        .as_ref()
                        .is_some_and(|request| request.operation_id == operation_id)
                {
                    super::journal::Store::open(
                        &self.endpoint,
                        Path::new(self.root()),
                        self.connection.welcome(),
                    )?
                    .finish(operation_id.0)?;
                    self.creation = None;
                }
                return Err(error);
            }
        };
        if let Some(create) = &self.creation {
            verify_creation(create, &response)?;
        }
        let receipt = self.lookup(operation_id)?;
        ensure!(
            receipt.task.task_id == response.task.task_id
                && receipt.task.title == title
                && receipt.task.revision.0 == response.task.revision.0,
            "Wrong creation"
        );
        Ok(receipt)
    }

    fn executor(&mut self) -> Result<(String, hub_protocol::TaskOptions)> {
        ensure!(
            self.connection.configured_context(),
            "Missing agents.select"
        );
        let selection = self.selected.as_ref().context("Select an agent")?;
        let current = available_agents(&mut self.connection, &self.project)?;
        ensure!(
            current.iter().any(|item| item.backend == selection.backend
                && item.model == selection.model
                && item.mode == selection.mode
                && item.cli == selection.cli),
            "Agent changed"
        );
        if let Some(task) = &self.existing {
            ensure!(
                task.agent == selection.backend && selection.supports_options(&task.options),
                "Wrong agent or options"
            );
            return Ok((task.agent.clone(), task.options.clone()));
        }
        let mut options = default_options();
        if self.explicit_model {
            options.model = selection.model.clone();
        }
        Ok((selection.backend.clone(), options))
    }
    pub fn lookup(&mut self, operation_id: OperationId) -> Result<Receipt> {
        self.check()?;
        let project_id = self.project.project_id.clone();
        let client = &mut self.connection.client;
        if client.view().is_none() {
            client.subscribe(project_id.clone()).map_err(failure)?;
        }
        let receipt = if let Some(create) = self
            .creation
            .as_ref()
            .filter(|cmd| cmd.operation_id == operation_id)
        {
            let receipt = client.recover_selected(create).map_err(failure)?;
            verify_creation(create, &receipt)?;
            if self.working() {
                super::journal::Store::open(
                    &self.endpoint,
                    Path::new(self.root()),
                    self.connection.welcome(),
                )?
                .finish(operation_id.0)?;
            }
            receipt
        } else {
            client
                .call(OperationGet {
                    project_id,
                    operation_id,
                })
                .map_err(failure)?
        };
        Ok(receipt)
    }

    pub fn verify_completed_receipt(&mut self, task: &str, operation: &OperationId) -> Result<()> {
        self.check()?;
        let project_id = self.project.project_id.clone();
        let client = &mut self.connection.client;
        match client.call(OperationGet {
            project_id,
            operation_id: operation.clone(),
        }) {
            Ok(receipt) => {
                ensure!(
                    receipt.operation_id == *operation && receipt.task.task_id == task,
                    "Receipt changed"
                );
                Ok(())
            }
            // Only a previously acknowledged submission may fall back to both live projections.
            Err(Error::Remote(remote))
                if remote.data.kind == Kind::OutcomeUnknown && remote.data.reason.is_none() =>
            {
                Ok(())
            }
            Err(error) => Err(failure(error)),
        }
    }

    pub fn attempt_run(
        &mut self,
        task: &str,
        operation: &OperationId,
        run: u32,
        queued_at: Option<u64>,
    ) -> Result<Option<u32>> {
        self.check()?;
        let project_id = self.project.project_id.clone();
        let client = &mut self.connection.client;
        client.subscribe(project_id.clone()).map_err(failure)?;
        let reply = client
            .call(GetTask {
                project_id: project_id.clone(),
                task_id: task.to_owned(),
            })
            .map_err(failure)?;
        let view = client.view().context("Subscription changed")?;
        ensure!(
            reply.project_id == project_id
                && view.project_id == project_id
                && reply.task.task_id == task,
            "Task changed"
        );
        let mut cards = view.tasks.iter().filter(|card| card.task_id == task);
        ensure!(
            cards
                .next()
                .is_some_and(|card| card.revision.0 == reply.task.revision.0)
                && cards.next().is_none(),
            "Task changed"
        );
        ensure!(
            !view.queue.iter().any(|entry| entry.task_id == task)
                && !view.active.iter().any(|entry| entry.task_id == task),
            "Task still active"
        );
        let can_retire = queued_at.is_some_and(|revision| reply.task.revision.0 > revision);
        reconcile_attempt(
            &reply.attempts,
            &view.results,
            task,
            operation,
            run,
            can_retire,
        )
    }

    pub fn bind_ready(&mut self, plan: &Plan, ready: &Outcome) -> Result<PreparedCheckout> {
        ensure!(
            ready.task_id == plan.task_id && ready.state == State::Ready,
            "Wrong prepared task"
        );
        let target = PreparedCheckout {
            task_id: plan.task_id.clone(),
            revision: ready.revision,
            rules_revision: plan.rules_revision,
            repository_id: self.project.repository_id.clone(),
            actual_root: plan.execution_dir.clone(),
            mode: mode_name(plan.mode).to_owned(),
            branch: plan.branch.clone(),
            sha: ready.prepared_sha.clone().context("Missing SHA")?,
        };
        if self.working() {
            ensure!(
                ready.project_id == self.project.project_id
                    && super::agent_hub::matches_root(&plan.actual_root, &self.project.actual_root),
                "Wrong prepared task"
            );
            self.pin_target(&target)?;
        }
        Ok(target)
    }

    fn pin_target(&mut self, target: &PreparedCheckout) -> Result<()> {
        let root = Path::new(&self.project.actual_root);
        let copy = Path::new(&target.actual_root);
        ensure!(
            target.repository_id == self.project.repository_id
                && ((target.mode == "shared" && self.directory.matches(copy))
                    || (target.mode == "isolated" && !self.directory.matches(copy))),
            "Wrong prepared root"
        );
        if self.endpoint.is_remote() {
            return self.verify_target(target);
        }
        let pin = crate::review::transfer::RegisteredCopy::capture(root, copy)?;
        self.verify_target(target)?;
        ensure!(pin.matches(root, copy), "Changed checkout");
        self.checkout = Some(pin);
        Ok(())
    }

    fn verify_target(&self, target: &PreparedCheckout) -> Result<()> {
        self.check()?;
        let root = Path::new(&self.project.actual_root);
        let copy = Path::new(&target.actual_root);
        if self.endpoint.is_remote() {
            super::ssh::checked_path(copy)?;
            ensure!(
                target.repository_id == self.project.repository_id
                    && !target.branch.is_empty()
                    && matches!(target.sha.len(), 40 | 64)
                    && target.sha.bytes().all(|c| c.is_ascii_hexdigit())
                    && ((target.mode == "shared" && copy == root)
                        || (target.mode == "isolated" && copy != root)),
                "Unknown SSH checkout"
            );
            return Ok(());
        }
        smol::block_on(crate::review::transfer::verify_checkout(
            root,
            copy,
            &target.branch,
            &target.sha,
        ))?;
        ensure!(
            self.checkout
                .as_ref()
                .is_none_or(|pin| pin.matches(root, copy)),
            "Changed checkout"
        );
        Ok(())
    }

    pub fn open_task(
        &mut self,
        card: &hub_protocol::Card,
        prompt: Option<&str>,
        rules_revision: hub_protocol::Counter,
    ) -> Result<(Option<Mode>, String, Option<PreparedCheckout>)> {
        ensure!(
            self.working()
                && self.creation.is_none()
                && self
                    .existing
                    .as_ref()
                    .is_none_or(|task| task.task_id == card.task_id),
            "Task already selected"
        );
        self.check()?;
        self.connection
            .client
            .subscribe(self.project.project_id.clone())
            .map_err(failure)?;
        self.reviewed = None;
        (self.agents, self.unavailable) = execution_offers(
            agent_list(&mut self.connection, &self.project)?,
            restricted_execution(self.connection.welcome()),
        );
        let detail = self
            .connection
            .client
            .call(GetTask {
                project_id: self.project.project_id.clone(),
                task_id: card.task_id.clone(),
            })
            .map_err(failure)?;
        let mode = task_mode(&detail)?;
        ensure!(
            self.supports_mode(mode)
                && detail.task.opinion_of.is_none()
                && card.opinion_of.is_none(),
            "Unsupported target"
        );
        ensure!(
            detail.project_id == self.project.project_id,
            "Wrong project"
        );
        let action = if mode.is_some() && detail.prepared.is_none() {
            if detail.task.task_id == card.task_id
                && detail.task.revision.0 == card.revision.0
                && !detail
                    .task
                    .allowed_actions
                    .iter()
                    .any(|name| name == "git.preview")
            {
                return Err(CheckoutUnavailable.into());
            }
            "git.preview"
        } else {
            "tasks.preview"
        };
        ensure!(
            detail
                .task
                .allowed_actions
                .iter()
                .any(|name| name == action)
                && self
                    .connection
                    .client
                    .view()
                    .is_some_and(|view| view.project_id == self.project.project_id
                        && view.tasks.iter().any(|row| row.task_id == card.task_id
                            && row.revision.0 == card.revision.0
                            && !row.archived
                            && row.allowed_actions.iter().any(|name| name == action))),
            "Task unavailable"
        );
        ensure!(
            mode.is_some() == self.git_access
                && detail.task.status == hub_protocol::TaskStatus::Planned
                && !detail.task.archived
                && detail.task.task_id == card.task_id
                && detail.task.title == card.title
                && detail.task.revision.0 == card.revision.0
                && prompt.is_none_or(|value| detail.prompt.as_deref() == Some(value))
                && detail.attempts.is_empty(),
            "Task changed"
        );
        if let Some(target) = &detail.prepared {
            ensure!(
                target.task_id == card.task_id
                    && target.revision.0 == card.revision.0
                    && target.rules_revision.0 == rules_revision.0
                    && Some(target.mode.as_str()) == mode.map(mode_name),
                "Task changed"
            );
            self.pin_target(target)
                .map_err(|error| error.context(CheckoutUnavailable))?;
        }
        let agent = detail.backend.context("Missing agent")?;
        let options = selected_options(detail.options.context("Task options unavailable")?);
        ensure!(
            hub_protocol::context::configured(&agent, &options),
            "Agent changed"
        );
        let selection = self
            .agents
            .iter()
            .find(|item| item.backend == agent && item.supports_options(&options))
            .context("Agent unavailable")?;
        self.selected = Some(selection.clone());
        self.existing = Some(ExistingTask {
            task_id: card.task_id.clone(),
            agent,
            options,
            mode,
        });
        Ok((
            mode,
            detail.prompt.context("Missing instructions")?,
            detail.prepared,
        ))
    }

    fn task_owner(&self, id: &str) -> Result<(&str, &hub_protocol::TaskOptions, Option<Mode>)> {
        if let Some(task) = &self.existing {
            ensure!(task.task_id == id, "Task changed");
            return Ok((&task.agent, &task.options, task.mode));
        }
        let command = self.creation.as_ref().context("Unknown task origin")?;
        Ok((&command.agent, &command.options, command.git_mode))
    }

    fn check_card(
        &mut self,
        query: &ContextPreview,
        queue: bool,
        git: Option<&PreparedCheckout>,
    ) -> Result<()> {
        let allowed = |actions: &[String]| {
            actions.iter().any(|name| name == "tasks.preview")
                && (!queue || actions.iter().any(|name| name == "queue.enqueue"))
        };
        let current = |card: &hub_protocol::Card| {
            card.opinion_of.is_none()
                && card.task_id == query.task_id
                && card.revision.0 == query.expected_revision.0
                && !card.archived
                && allowed(&card.allowed_actions)
        };
        ensure!(
            self.connection
                .client
                .view()
                .is_some_and(|view| view.tasks.iter().any(current)),
            "Task preview unavailable"
        );
        let detail = self
            .connection
            .client
            .call(GetTask {
                project_id: query.project_id.clone(),
                task_id: query.task_id.clone(),
            })
            .map_err(failure)?;
        ensure!(current(&detail.task), "Task changed");
        if self.working() {
            let (agent, options, mode) = self.task_owner(&query.task_id)?;
            ensure!(
                detail.project_id == self.project.project_id
                    && matches_prepared(git, detail.prepared.as_ref(), query.rules_revision),
                "Prepared checkout changed"
            );
            let actual =
                selected_options(detail.options.clone().context("Task options unavailable")?);
            ensure!(
                actual.model == options.model
                    && actual.mode == options.mode
                    && actual.effort == options.effort,
                "Task options changed"
            );
            ensure!(
                detail.backend.as_deref() == Some(agent)
                    && task_mode(&detail)? == mode
                    && detail.task.status == hub_protocol::TaskStatus::Planned
                    && detail.attempts.is_empty(),
                "Wrong task origin"
            );
        }
        Ok(())
    }

    pub fn check_ready(
        &mut self,
        git: Option<&PreparedCheckout>,
        query: &ContextPreview,
        result: &ContextPlan,
        queue: bool,
        profile: Option<&RuleProfile>,
    ) -> Result<()> {
        let digest = consent_digest(query, result, queue, profile)?;
        if !self.reviewed.is_some_and(|saved| saved.matches(digest)) {
            self.reviewed = None;
            bail!("Launch plan changed");
        }
        self.check()?;
        self.verify_boundary(query, result)?;
        ensure!(
            git.is_some() == self.git_access && self.supports_prepared(),
            "Wrong execution mode"
        );
        if self.working() {
            ensure!(
                self.supports_mode(self.task_owner(&query.task_id)?.2),
                "Execution unavailable"
            );
            let (agent, options) = self.executor()?;
            ensure!(
                agent == query.agent
                    && serde_json::to_value(&options)? == serde_json::to_value(&query.options)?
                    && self.selected().and_then(|item| item.cli.as_deref())
                        == result.context.access["cli"].as_str(),
                "Agent changed"
            );
            self.check_card(query, queue, git)?;
            if let Some(prepared) = git {
                ensure!(
                    self.endpoint.is_remote() || self.checkout.is_some(),
                    "Missing prepared checkout"
                );
                self.verify_target(prepared)?;
            }
        }
        Ok(())
    }

    pub fn context_query(
        &self,
        task_id: String,
        expected_revision: hub_protocol::Counter,
        rules_revision: hub_protocol::Counter,
        sources: Vec<hub_protocol::context::Source>,
    ) -> Result<ContextPreview> {
        let (agent, options) = if self.working() {
            let (agent, options, _) = self.task_owner(&task_id)?;
            (agent.to_owned(), options.clone())
        } else {
            ensure!(!sources.is_empty(), "Missing context");
            (
                "fixture".to_owned(),
                hub_protocol::TaskOptions {
                    mode: Some("offline".into()),
                    model: Some("scripted".into()),
                    effort: None,
                },
            )
        };
        Ok(ContextPreview {
            project_id: self.project.project_id.clone(),
            task_id,
            expected_revision,
            rules_revision,
            agent,
            options,
            action: "start".into(),
            target: hub_protocol::context::Target {
                repository_id: self.project.repository_id.clone(),
                mode: "shared".into(),
                base: "workspace".into(),
            },
            sources,
        })
    }

    pub fn supports_profiles(&self) -> bool {
        self.working()
            && self
                .connection
                .welcome()
                .capabilities
                .iter()
                .any(|name| name == "context.profile")
    }

    pub fn prepared_preview(
        &mut self,
        git: Option<&PreparedCheckout>,
        mut query: ContextPreview,
        queue: bool,
        profile: Option<&RuleProfile>,
        validate_sources: impl FnOnce() -> Result<()>,
    ) -> Result<(ContextPreview, ContextPlan)> {
        self.reviewed = None;
        if git.is_some_and(|copy| copy.mode == "isolated") {
            ensure!(self.source_protected(), NO_SOURCE_PROTECTION);
        }
        let rules = self.rules()?;
        if let Some(reason) = self.launch_restriction(&rules) {
            bail!(reason);
        }
        ensure!(
            git.is_some() == self.git_access
                && rules.git.is_some() == self.git_access
                && rules.rules_revision.0 == query.rules_revision.0,
            "Review rules again"
        );
        if let Some(prepared) = git {
            ensure!(
                query.task_id == prepared.task_id
                    && query.expected_revision.0 == prepared.revision.0,
                "Review Git again"
            );
        } else {
            ensure!(
                self.working() && query.target.base == "workspace" && query.target.mode == "shared",
                "Wrong workspace"
            );
        }
        ensure!(!queue || self.can_enqueue(), "Queue unavailable");
        if self.working() {
            ensure!(
                self.supports_mode(self.task_owner(&query.task_id)?.2),
                "Execution unavailable"
            );
            let (agent, options) = self.executor()?;
            ensure!(
                query.agent == agent
                    && serde_json::to_value(&query.options)? == serde_json::to_value(&options)?
                    && self.task_owner(&query.task_id)?.2.map(mode_name)
                        == git.map(|target| target.mode.as_str()),
                "Agent changed"
            );
        }
        query.project_id = self.project.project_id.clone();
        query.target.repository_id = self.project.repository_id.clone();
        if let Some(prepared) = git {
            query.target.base = "prepared".into();
            query.target.mode = prepared.mode.clone();
        }
        self.check_card(&query, queue, git)?;
        if self.working()
            && let Some(prepared) = git
        {
            ensure!(
                self.endpoint.is_remote() || self.checkout.is_some(),
                "Missing prepared checkout"
            );
            self.verify_target(prepared)?;
        }
        validate_sources()?;
        let issued = Instant::now();
        let result = if let Some(profile) = profile {
            ensure!(
                self.supports_profiles() && profile.prefix().is_ok(),
                "Invalid rule profile"
            );
            self.connection.client.call(ProfilePreview {
                preview: query.clone(),
                confirm_method: if queue {
                    ConfirmMethod::Enqueue
                } else {
                    ConfirmMethod::Start
                },
                rule_profile: profile.clone(),
            })
        } else if queue {
            self.connection
                .client
                .call(EnqueuePreview::new(query.clone()))
        } else {
            self.connection.client.call(ConfirmPreview {
                preview: query.clone(),
                confirm_method: ConfirmMethod::Start,
            })
        }
        .map_err(failure)?;
        if self.working() {
            ensure!(
                self.selected().and_then(|item| item.cli.as_deref())
                    == result.context.access["cli"].as_str()
                    && serde_json::to_value(&rules)?
                        == serde_json::to_value(&result.context.rules)?,
                "Execution changed"
            );
        }
        let target = &result.context.target;
        ensure!(
            if let Some(prepared) = git {
                target.actual_root == prepared.actual_root
                    && target.branch.as_ref() == Some(&prepared.branch)
                    && target.sha.as_ref() == Some(&prepared.sha)
                    && target.target.mode == prepared.mode
                    && target.target.repository_id == self.project.repository_id
                    && target.target.base == "prepared"
            } else {
                super::agent_hub::matches_root(&target.actual_root, &self.project.actual_root)
                    && target.branch.is_none()
                    && target.sha.is_none()
            },
            "Unexpected checkout"
        );
        self.verify_boundary(&query, &result)?;
        self.reviewed = Some(Reviewed {
            issued,
            digest: consent_digest(&query, &result, queue, profile)?,
        });
        Ok((query, result))
    }

    pub fn verify_launch(
        &self,
        receipt: &Receipt,
        task: &str,
        operation: &OperationId,
        revision: hub_protocol::Counter,
        queue: bool,
    ) -> Result<()> {
        ensure!(
            receipt.project_id == self.project.project_id
                && receipt.operation_id == *operation
                && receipt.task.task_id == task
                && revision.0.checked_add(1) == Some(receipt.task.revision.0)
                && !receipt.task.archived
                && if queue {
                    receipt.active.is_none()
                } else {
                    receipt
                        .active
                        .as_ref()
                        .is_some_and(|active| active.task_id == task)
                },
            "Invalid execution receipt"
        );
        if self.working() {
            super::journal::Store::open(
                &self.endpoint,
                Path::new(self.root()),
                self.connection.welcome(),
            )?
            .finish(operation.0)?;
        }
        Ok(())
    }

    pub fn launch(
        &mut self,
        query: ContextPreview,
        plan: &ContextPlan,
        queue: bool,
        profile: Option<&RuleProfile>,
        operation: OperationId,
    ) -> Result<Receipt> {
        let issued = consume_consent(&mut self.reviewed, &query, plan, queue, profile)
            .context(RefreshRequired)?;
        self.check().context(RefreshRequired)?;
        self.verify_boundary(&query, plan)
            .context(RefreshRequired)?;
        if query.project_id != self.project.project_id || !self.supports_prepared() {
            return Err(anyhow::anyhow!("Wrong project").context(RefreshRequired));
        }
        use super::journal::{Action, Record, Store};
        let task = query.task_id.clone();
        let revision = query.expected_revision;
        enum Dispatch {
            Start(hub_protocol::context::ConfirmStart),
            Queue(hub_protocol::context::ConfirmEnqueue),
        }
        let dispatch = if let Some(profile) = profile {
            ensure!(self.supports_profiles(), "Profile unavailable");
            let request = ProfilePreview {
                preview: query,
                confirm_method: if queue {
                    ConfirmMethod::Enqueue
                } else {
                    ConfirmMethod::Start
                },
                rule_profile: profile.clone(),
            };
            if queue {
                request
                    .enqueue(plan, operation.clone())
                    .map(Dispatch::Queue)
            } else {
                request
                    .confirm(plan, operation.clone())
                    .map(Dispatch::Start)
            }
        } else if queue {
            EnqueuePreview::new(query)
                .confirm(plan, operation.clone())
                .map(Dispatch::Queue)
        } else {
            ConfirmPreview {
                preview: query,
                confirm_method: ConfirmMethod::Start,
            }
            .confirm(plan, operation.clone())
            .map(Dispatch::Start)
        }
        .map_err(Error::Protocol)
        .map_err(failure)
        .context(RefreshRequired)?;
        let store = if self.endpoint.is_working() {
            let store = Store::open(
                &self.endpoint,
                Path::new(self.root()),
                self.connection.welcome(),
            )
            .context(RefreshRequired)?;
            let action = if queue {
                Action::Queue
            } else if self.git_access {
                Action::Prepared
            } else {
                Action::Start
            };
            store
                .begin(&Record::new(operation.0, action, &task, revision.0))
                .context(RefreshRequired)?;
            Some(store)
        } else {
            None
        };
        if let Err(error) = self.check().and_then(|()| {
            ensure!(
                issued.elapsed() < Duration::from_secs(300),
                "Launch plan expired"
            );
            Ok(())
        }) {
            if let Some(store) = &store {
                store.finish(operation.0)?;
            }
            return Err(error.context(RefreshRequired));
        }
        let client = &mut self.connection.client;
        let result = match dispatch {
            Dispatch::Start(command) => client.call(command),
            Dispatch::Queue(command) => client.call(command),
        }
        .map_err(write_failure);
        if let Some(store) = store {
            if let Ok(receipt) = &result {
                self.verify_launch(receipt, &task, &operation, revision, queue)?;
            }
            if result.as_ref().is_err_and(|e| e.is::<RefreshRequired>()) {
                store.finish(operation.0)?;
            }
        }
        result
    }
}

fn write_failure(error: Error) -> anyhow::Error {
    if super::journal::rejected(&error) {
        failure(error).context(RefreshRequired)
    } else {
        failure(error)
    }
}

#[test]
fn refused_confirmation_requires_a_new_plan_but_unknown_write_keeps_uuid() {
    for (kind, refresh) in [
        (Kind::StaleRules, true),
        (Kind::Unavailable, false),
        (Kind::Busy, true),
        (Kind::StaleResult, true),
        (Kind::OutcomeUnknown, false),
        (Kind::OperationConflict, false),
    ] {
        let error = write_failure(Error::Remote(hub_protocol::RpcError {
            code: -1,
            message: String::new(),
            data: hub_protocol::ErrorData { reason: None, kind },
        }));
        assert_eq!(error.is::<RefreshRequired>(), refresh);
    }
    let lost = write_failure(Error::Io(std::io::ErrorKind::UnexpectedEof.into()));
    assert!(needs_access(&lost));
    assert!(!lost.is::<RefreshRequired>());
}

#[derive(Debug)]
pub struct RefreshRequired;
impl std::fmt::Display for RefreshRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Refresh Git preview")
    }
}

// None means a terminal operation was positively identified, never a missing UUID.
fn reconcile_attempt(
    card: &[hub_protocol::Attempt],
    results: &[hub_protocol::Attempt],
    task: &str,
    operation: &OperationId,
    run: u32,
    can_retire: bool,
) -> Result<Option<u32>> {
    let candidate = card
        .iter()
        .find(|attempt| attempt.task_id == task && attempt.run.get() == run)
        .and_then(|attempt| attempt.operation_id.as_ref())
        .context("Missing operation")?;
    let attempt = unique_attempt(card, task, candidate)?.context("Missing attempt")?;
    let other = unique_attempt(results, task, candidate)?.context("Missing operation")?;
    ensure!(
        other.run == attempt.run
            && other.step == attempt.step
            && other.state == attempt.state
            && other.retry_of == attempt.retry_of
            && other.rework_of == attempt.rework_of
            && matches!(
                attempt.state,
                hub_protocol::RunState::Completed
                    | hub_protocol::RunState::Failed
                    | hub_protocol::RunState::Interrupted
            ),
        "Inconsistent attempt"
    );
    if candidate != operation {
        ensure!(
            can_retire
                && unique_attempt(card, task, operation)?.is_none()
                && unique_attempt(results, task, operation)?.is_none(),
            "Unconfirmed origin"
        );
        return Ok(None);
    }
    Ok((attempt.state != hub_protocol::RunState::Interrupted).then_some(run))
}

fn unique_attempt<'a>(
    attempts: &'a [hub_protocol::Attempt],
    task: &str,
    operation: &OperationId,
) -> Result<Option<&'a hub_protocol::Attempt>> {
    let mut matching = attempts
        .iter()
        .filter(|entry| entry.operation_id.as_ref() == Some(operation));
    let Some(entry) = matching.next() else {
        return Ok(None);
    };
    ensure!(
        entry.task_id == task
            && matching.next().is_none()
            && attempts
                .iter()
                .filter(|other| other.task_id == task && other.run == entry.run)
                .count()
                == 1,
        "Ambiguous attempt"
    );
    Ok(Some(entry))
}

pub(super) fn selected_options(options: hub_protocol::TaskOptions) -> hub_protocol::TaskOptions {
    hub_protocol::TaskOptions {
        model: options.model.filter(|value| !value.is_empty()),
        mode: options.mode.filter(|value| !value.is_empty()),
        effort: options.effort.filter(|value| !value.is_empty()),
    }
}

#[test]
fn empty_card_options_inherit_without_dropping_an_explicit_mode() {
    let mut options = hub_protocol::TaskOptions {
        model: Some(String::new()),
        mode: Some(String::new()),
        effort: Some(String::new()),
    };
    assert!(hub_protocol::context::configured(
        "qwen",
        &selected_options(options.clone())
    ));
    options.mode = Some("offline".into());
    assert!(!hub_protocol::context::configured(
        "qwen",
        &selected_options(options)
    ));
}

fn default_options() -> hub_protocol::TaskOptions {
    hub_protocol::TaskOptions {
        mode: None,
        model: None,
        effort: None,
    }
}
fn normalize_edit(edit: &mut hub_protocol::Edit) {
    edit.options = edit.options.take().map(selected_options);
}

pub(super) fn verify_edit_options(
    connection: &mut Connection,
    project: &Resolved,
    edit: &mut hub_protocol::Edit,
) -> Result<(), Kind> {
    normalize_edit(edit);
    let Some(options) = edit.options.as_ref() else {
        return Ok(());
    };
    let detail = connection
        .client
        .call(GetTask {
            project_id: project.project_id.clone(),
            task_id: edit.task_id.clone(),
        })
        .map_err(|error| match error {
            Error::Remote(remote) => remote.data.kind,
            Error::Protocol(kind) => kind,
            Error::Io(_) => Kind::Unavailable,
        })?;
    if detail.project_id != project.project_id
        || edit.project_id != project.project_id
        || detail.task.task_id != edit.task_id
    {
        return Err(Kind::WrongProject);
    }
    if detail.task.revision.0 != edit.expected_revision.0 {
        return Err(Kind::StaleRevision);
    }
    if !detail
        .task
        .allowed_actions
        .iter()
        .any(|name| name == "tasks.edit")
    {
        return Err(Kind::AccessDenied);
    }
    let backend = detail.backend.ok_or(Kind::Unavailable)?;
    let agents = available_agents(connection, project).map_err(|_| Kind::Unavailable)?;
    if !agents
        .iter()
        .any(|item| item.backend == backend && item.supports_options(options))
    {
        return Err(Kind::Unsupported);
    }
    Ok(())
}

#[test]
fn configured_edit_serializes_inherited_fields_and_explicit_clear() -> Result<()> {
    for model in ["codex-test", ""] {
        let mut edit = hub_protocol::Edit {
            project_id: hub_protocol::ProjectId("test".into()),
            operation_id: OperationId(uuid::Uuid::new_v4()),
            task_id: "card".into(),
            expected_revision: hub_protocol::Counter(1),
            prompt: None,
            options: Some(hub_protocol::TaskOptions {
                model: Some(model.into()),
                mode: Some(String::new()),
                effort: Some(String::new()),
            }),
        };
        normalize_edit(&mut edit);
        let sent = serde_json::to_value(&edit)?;
        assert_eq!(
            sent.get("options"),
            Some(
                &serde_json::json!({"model":(!model.is_empty()).then_some(model),"mode":null,"effort":null})
            )
        );
    }
    Ok(())
}

#[test]
fn configured_options_require_the_available_model() -> Result<()> {
    let mut agent: hub_protocol::AgentInfo = serde_json::from_value(serde_json::json!({
        "backend":"codex","cli":"/test/codex","state":"available","model":"a".repeat(128)
    }))?;
    let mut options = default_options();
    assert!(agent.supports_options(&options));
    options.model = agent.model.clone();
    assert!(agent.supports_options(&options));
    options.mode = Some("read-only".into());
    assert!(!agent.supports_options(&options));
    options.mode = Some("on-request".into());
    assert!(!agent.supports_options(&options));
    options.mode = None;
    options.effort = Some("high".into());
    assert!(!agent.supports_options(&options));
    options.effort = None;
    options.model = Some("another".into());
    assert!(!agent.supports_options(&options));
    for name in ["a".repeat(129), "b+name".into(), "-x".into()] {
        agent.model = Some(name);
        options.model = agent.model.clone();
        assert!(!agent.supports_options(&options));
    }
    Ok(())
}

pub(super) fn available_agents(
    connection: &mut Connection,
    project: &Resolved,
) -> Result<Vec<hub_protocol::AgentInfo>> {
    Ok(execution_agents(
        agent_list(connection, project)?,
        restricted_execution(connection.welcome()),
    ))
}

pub(super) fn execution_agents(
    list: Vec<hub_protocol::AgentInfo>,
    native: bool,
) -> Vec<hub_protocol::AgentInfo> {
    execution_offers(list, native).0
}

type Offers = (Vec<hub_protocol::AgentInfo>, Vec<(String, &'static str)>);

fn execution_offers(list: Vec<hub_protocol::AgentInfo>, native: bool) -> Offers {
    let mut unavailable = Vec::new();
    let mut agents = Vec::new();
    for agent in list {
        let reason = if agent.reason.as_deref() == Some("card_only") {
            "Task cards only. Hub cannot securely launch this agent."
        } else if agent.authorization.as_deref() == Some("unauthorized") {
            "Agent authorization is required."
        } else if agent.state != "available" || (native && agent.reason.is_some()) {
            "Hub reports that this agent is unavailable."
        } else if !valid_cli(&agent) {
            "Hub did not provide an absolute CLI path."
        } else if !agent.supports_options(&default_options()) {
            "This agent or model is unsupported."
        } else {
            agents.push(agent);
            continue;
        };
        if !agent.backend.contains(char::is_control) {
            unavailable.push((agent.backend, reason));
        }
    }
    (agents, unavailable)
}

fn valid_cli(agent: &hub_protocol::AgentInfo) -> bool {
    agent
        .cli
        .as_deref()
        .is_some_and(|cli| Path::new(cli).is_absolute() && !cli.contains(char::is_control))
}

#[test]
fn card_agent_does_not_authorize_execution() -> Result<()> {
    let cli = if cfg!(windows) {
        "C:/local/test.exe"
    } else {
        "/local/test"
    };
    let agent: hub_protocol::AgentInfo = serde_json::from_value(
        serde_json::json!({"backend":"claude","state":"available","cli":cli}),
    )?;
    assert_eq!(execution_agents(vec![agent.clone()], true).len(), 1);
    let mut restricted = agent;
    restricted.reason = Some("card_only".into());
    assert_eq!(selectable(vec![restricted.clone()]).len(), 1);
    for native in [true, false] {
        let (available, unavailable) = execution_offers(vec![restricted.clone()], native);
        assert!(available.is_empty());
        assert_eq!(
            unavailable,
            [(
                "claude".into(),
                "Task cards only. Hub cannot securely launch this agent."
            )]
        );
    }
    Ok(())
}

pub(super) fn agent_list(
    connection: &mut Connection,
    project: &Resolved,
) -> Result<Vec<hub_protocol::AgentInfo>> {
    ensure!(
        (connection.configured_context()
            || (matches!(connection.welcome().version.as_str(), "1.7" | "1.8" | "1.9")
                && connection
                    .welcome()
                    .capabilities
                    .iter()
                    .any(|name| name == "agents.select")))
            && connection.client.view().is_some(),
        "Subscription required"
    );
    let reply = connection
        .client
        .call(hub_protocol::Agents {
            project_id: project.project_id.clone(),
        })
        .map_err(failure)?;
    ensure!(reply.project_id == project.project_id, "Wrong project");
    Ok(reply.agents)
}
pub(super) fn selectable(agents: Vec<hub_protocol::AgentInfo>) -> Vec<hub_protocol::AgentInfo> {
    agents
        .into_iter()
        .filter(|agent| {
            valid_cli(agent)
                && agent.state == "available"
                && agent.authorization.as_deref() != Some("unauthorized")
                && agent.supports_options(&default_options())
        })
        .collect()
}
fn verify_creation(command: &git::SelectedCreate, receipt: &Receipt) -> Result<()> {
    let revision = 1
        + u64::from(command.git_mode == Some(Mode::Isolated))
        + u64::from(command.options.model.is_some());
    ensure!(
        receipt.project_id == command.project_id
            && receipt.operation_id == command.operation_id
            && receipt.task.status == hub_protocol::TaskStatus::Planned
            && receipt.task.title == command.title
            && receipt.task.revision.0 == revision
            && !receipt.task.archived
            && receipt.active.is_none()
            && !receipt.task.task_id.is_empty(),
        "Wrong creation"
    );
    Ok(())
}

#[test]
fn configured_creation_binds_exact_revision_and_title() -> Result<()> {
    for mode in [None, Some(Mode::Shared), Some(Mode::Isolated)] {
        for model in [None, Some("local-model".to_string())] {
            let operation = OperationId(uuid::Uuid::new_v4());
            let command = git::SelectedCreate {
                project_id: serde_json::from_str("\"p1\"")?,
                operation_id: operation.clone(),
                title: "Test".into(),
                prompt: "Verify".into(),
                agent: "codex".into(),
                options: hub_protocol::TaskOptions {
                    model: model.clone(),
                    ..default_options()
                },
                git_mode: mode,
                rules_revision: hub_protocol::Counter(1),
            };
            let expected = match (mode, model.is_some()) {
                (Some(Mode::Isolated), true) => 3,
                (Some(Mode::Isolated), false) | (_, true) => 2,
                _ => 1,
            };
            let mut receipt: Receipt = serde_json::from_value(
                serde_json::json!({"project_id":"p1","operation_id":operation,"task":{"task_id":"7","title":"Test","status":"planned","revision":expected.to_string(),"archived":false,"allowed_actions":[]}}),
            )?;
            verify_creation(&command, &receipt)?;
            receipt.task.revision.0 += 1;
            assert!(verify_creation(&command, &receipt).is_err());
            receipt.task.revision.0 -= 1;
            receipt.task.title.push('!');
            assert!(verify_creation(&command, &receipt).is_err());
        }
    }
    Ok(())
}

fn recovery_project(directory: &Directory, project: &Resolved) -> bool {
    project.confirmed
        && super::agent_hub::matches_root(&project.canonical_root, &project.actual_root)
        && directory.matches(Path::new(&project.canonical_root))
}

#[test]
fn receipt_recovery_requires_same_physical_root() -> Result<()> {
    let home = tempfile::tempdir()?;
    let first = home.path().join("A/магазин");
    let other = home.path().join("B/магазин");
    std::fs::create_dir_all(&first)?;
    std::fs::create_dir_all(&other)?;
    let directory = Directory::capture(&first)?;
    let resolved = |root: &Path| {
        serde_json::from_value::<Resolved>(
            serde_json::json!({"project_id":"renewed","repository_id":"new","canonical_root":root,"actual_root":root,"confirmed":true}),
        )
    };
    assert!(recovery_project(&directory, &resolved(&first)?));
    assert!(!recovery_project(&directory, &resolved(&other)?));
    std::fs::rename(&first, home.path().join("old"))?;
    std::fs::create_dir(&first)?;
    assert!(!recovery_project(&directory, &resolved(&first)?));
    Ok(())
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Isolated => "isolated",
        Mode::Shared => "shared",
    }
}
fn matches_prepared(
    expected: Option<&PreparedCheckout>,
    current: Option<&PreparedCheckout>,
    rules: hub_protocol::Counter,
) -> bool {
    match (expected, current) {
        (None, None) => true,
        (Some(expected), Some(current)) => {
            expected.task_id == current.task_id
                && expected.revision.0 == current.revision.0
                && current.rules_revision.0 == rules.0
                && expected.repository_id == current.repository_id
                && expected.mode == current.mode
                && expected.actual_root == current.actual_root
                && expected.branch == current.branch
                && expected.sha == current.sha
        }
        _ => false,
    }
}

fn task_mode(detail: &hub_protocol::GetTaskReply) -> Result<Option<Mode>> {
    match detail.git_mode.as_deref() {
        Some("workspace") => Ok(None),
        Some("isolated") => Ok(Some(Mode::Isolated)),
        Some("shared") => Ok(Some(Mode::Shared)),
        _ => bail!("Unknown task mode"),
    }
}

#[test]
fn existing_checkout_requires_fresh_matching_evidence() -> Result<()> {
    let saved = serde_json::json!({
        "task_id":"8","revision":"4","rules_revision":"2","repository_id":"repo",
        "actual_root":"/tmp/A","mode":"isolated","branch":"topic","sha":"b".repeat(40)
    });
    let target: PreparedCheckout = serde_json::from_value(saved.clone())?;
    let matches = |current: Option<&PreparedCheckout>| {
        matches_prepared(Some(&target), current, hub_protocol::Counter(2))
    };
    assert!(matches(Some(&target)));
    assert!(!matches(None));
    for field in [
        "task_id",
        "revision",
        "rules_revision",
        "repository_id",
        "actual_root",
        "mode",
        "branch",
        "sha",
    ] {
        let mut changed = saved.clone();
        changed[field] = "9".into();
        let other: PreparedCheckout = serde_json::from_value(changed)?;
        assert!(!matches(Some(&other)), "{field}");
    }
    Ok(())
}
