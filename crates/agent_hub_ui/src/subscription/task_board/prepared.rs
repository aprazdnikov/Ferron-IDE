use super::*;
use crate::context::{ContextDraft, safe_text};
use agent_hub::client::connection::Endpoint;
use agent_hub::client::git_preview::NO_SOURCE_PROTECTION;
use agent_hub::client::git_preview::{AccessRefused, CheckoutUnavailable, Review, Stand};
use anyhow::{Result, ensure};

const UNVERIFIED_TASK: &str =
    "Could not verify the task or working copy. Check Hub compatibility and reopen the task.";

fn target_description(root: &str, branch: Option<&str>, sha: Option<&str>) -> String {
    let mut path = root.to_owned();
    if let Some(branch) = branch.filter(|name| !name.is_empty()) {
        path.push_str(" · ");
        path.push_str(branch);
    }
    if let Some(sha) = sha.filter(|value| !value.is_empty()) {
        path.push('\n');
        path.push_str(sha);
    }
    path
}

#[test]
fn workspace_has_no_empty_checkout_separator() {
    assert_eq!(target_description("/work", None, None), "/work");
    assert_eq!(
        target_description("/work", Some("main"), Some("sha")),
        "/work · main\nsha"
    );
}

fn access_description(
    access: &serde_json::Value,
    model: Option<&str>,
    base: &str,
    mode: &str,
    ru: bool,
) -> String {
    let language = super::board_language(ru);
    let tr = |text: &'static str| language.translate(text);
    let unknown = tr("Unknown");
    let field = |key: &str| {
        access
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or(unknown)
    };
    let model = model.unwrap_or_else(|| tr("Unknown model"));
    let policy = access
        .get("effective")
        .filter(|value| value.is_object())
        .unwrap_or(access);
    let network = match policy["network"]
        .as_bool()
        .or_else(|| access["network"].as_bool())
    {
        Some(true) => tr("Network · Allowed").to_owned(),
        Some(false) => tr("Network · Blocked").to_owned(),
        None => format!("{} · {unknown}", tr("Network")),
    };
    let boundary = match (base, mode) {
        ("workspace", "shared") => tr("Workspace · source folder writable"),
        ("prepared", "shared") => tr("Git · shared checkout writable"),
        ("prepared", "isolated")
            if access["source_protection"] != "os_readonly"
                || access["effective"]["source_writable"] != false =>
        {
            tr("Git · separate checkout, source protection unverified")
        }
        ("prepared", "isolated") => tr(
            "Git · separate checkout. The OS blocks writes to the source by the agent and its descendants.",
        ),
        _ => unknown,
    };
    let profile = match field("profile") {
        "configured" => tr("Configured"),
        "offline" => tr("Offline"),
        other => other,
    };
    let cli = field("cli");
    let approval = match policy["approval"]
        .as_str()
        .unwrap_or_else(|| field("approval"))
    {
        "provider" => tr("Approval · Provider").to_owned(),
        "ask" => tr("Approval · Ask").to_owned(),
        other => format!("{} · {other}", tr("Approval")),
    };
    let mut details = String::new();
    if let Some(mode) = policy["mode"].as_str() {
        let effort = policy["effort"].as_str().unwrap_or("—");
        let writable = match policy["source_writable"].as_bool() {
            Some(true) => tr("allowed"),
            Some(false) => tr("blocked"),
            None => unknown,
        };
        details = format!(
            "{} · {mode}\n{} · {effort}\n{} · {writable}\n",
            tr("Mode"),
            tr("Effort"),
            tr("Source writes")
        );
    }
    format!(
        "{} · {model}\n{} · {profile}\nCLI · {cli}\n{network}\n{approval}\n{details}{boundary}",
        tr("Model"),
        tr("Access profile")
    )
}

#[test]
fn preview_displays_network_policy_and_execution_boundary() {
    for (ru, allowed, denied, isolated) in [
        (true, "Разрешена", "Запрещена", "ОС запрещает"),
        (false, "Allowed", "Blocked", "The OS blocks writes"),
    ] {
        for network in [true, false] {
            let access = serde_json::json!({"source_protection":"os_readonly","effective":{"source_writable":false},"cli":"test-cli","approval":"provider","profile":"configured","network":network});
            let shown = access_description(&access, Some("model-a"), "prepared", "isolated", ru);
            for item in [
                "test-cli",
                "model-a",
                if ru {
                    "Согласование · У провайдера"
                } else {
                    "Approval · Provider"
                },
                if ru {
                    "Настроенный"
                } else {
                    "Configured"
                },
                isolated,
                if network { allowed } else { denied },
            ] {
                assert!(shown.contains(item));
            }
            let mut ask = access.clone();
            ask["approval"] = serde_json::json!("ask");
            assert!(
                access_description(&ask, None, "prepared", "isolated", ru).contains(if ru {
                    "Согласование · По запросу"
                } else {
                    "Approval · Ask"
                })
            );
            assert!(!shown.contains('{'));
            let unknown = access_description(
                &serde_json::json!({"profile":"custom-policy", "approval":"custom-approval"}),
                None,
                "workspace",
                "shared",
                ru,
            );
            assert!(unknown.contains("custom-policy") && unknown.contains("custom-approval"));
            assert!(
                !access_description(&access, None, "workspace", "shared", ru).contains(isolated)
            );
        }
    }
}

#[test]
fn effective_pi_approval_is_independent_of_thinking() {
    for ru in [true, false] {
        for approval in ["default", "yolo"] {
            let access = serde_json::json!({"approval":"provider","network":false,"effective":{"mode":"high","approval":approval,"network":false,"source_writable":true,"effort":null}});
            let description = access_description(&access, None, "workspace", "shared", ru);
            let label = if ru {
                "Согласование"
            } else {
                "Approval"
            };
            assert!(description.contains(&format!("{label} · {approval}")));
            for value in [
                "high",
                approval,
                "—",
                if ru { "Запрещена" } else { "Blocked" },
            ] {
                assert!(description.contains(value));
            }
        }
    }
}

fn execution_text(
    rules: &context::Rules,
    profile: Option<&context::RuleProfile>,
    prompt: &str,
    draft: &ContextDraft,
    working: bool,
) -> Result<String> {
    let mut base = context_preview::rules_prefix(rules)
        .ok_or_else(|| anyhow::anyhow!("Incompatible rules"))?;
    if let Some(profile) = profile {
        base.push_str(
            &profile
                .prefix()
                .map_err(|_| anyhow::anyhow!("Invalid rule profile"))?,
        );
    }
    base.push_str(prompt);
    draft
        .execution_prompt(&base, working)
        .map_err(anyhow::Error::msg)
}

pub(super) fn request(
    endpoint: Option<Endpoint>,
    home: &Path,
    root: &Path,
    git_access: bool,
) -> Result<Stand> {
    let id = OperationId(Uuid::new_v4());
    if let Some(endpoint) = endpoint {
        return Stand::request_working(endpoint, home, root, id, git_access);
    }
    #[cfg(feature = "git-context-test")]
    if root == home.join("repo") && home.join("git-stand").is_file() {
        return Stand::request(home, id, || {});
    }
    anyhow::bail!("Working profile required")
}
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Access,
    WorkspaceAccess,
    Workspace,
    Agent(usize, bool),
    Profile(Option<usize>),
    VerifyOrigin(usize),
    ForgetOrigin(usize),
    Shared,
    Isolated,
    Prepare,
    Refresh,
    Status,
    Reauthorize,
    Preview(bool),
    Confirm(bool),
    Lookup,
    EditSources,
    ToggleSelection,
    ReplaceSelection,
    Exclude(usize),
    RemoveFrame(usize, usize),
    FinishManual,
    Exit,
}

#[derive(Clone)]
pub(in crate::subscription) struct RemoteStart {
    profile: PathBuf,
    root: PathBuf,
    operation: OperationId,
    task: String,
    revision: Counter,
    queue: bool,
    git_access: bool,
}

#[derive(Default, Clone)]
pub(in crate::subscription) struct RemoteStarts(Arc<std::sync::Mutex<Vec<RemoteStart>>>);
impl RemoteStarts {
    fn insert(&self, start: RemoteStart) -> Result<()> {
        let mut records = self.0.lock().map_err(|_| anyhow::anyhow!("Receipt lock"))?;
        ensure!(
            !records
                .iter()
                .any(|entry| entry.profile == start.profile && entry.root == start.root),
            "Reconcile first"
        );
        records.push(start);
        Ok(())
    }
    fn find(&self, profile: &Path, root: &Path) -> Option<RemoteStart> {
        self.0
            .lock()
            .ok()?
            .iter()
            .find(|entry| entry.profile == profile && entry.root == root)
            .cloned()
    }
    fn remove(&self, operation: &OperationId) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt lock"))?
            .retain(|entry| entry.operation != *operation);
        Ok(())
    }
}

pub(super) struct Flow {
    profile: Option<context::RuleProfile>,
    remote_starts: Option<RemoteStarts>,
    stand: Option<Stand>,
    title: String,
    prompt: String,
    rules: context::Rules,
    stage: Stage,
    error: Option<String>,
    reconnect: bool,
    evicted: bool,
    unknown: bool,
    checkout_unavailable: bool,
}

#[derive(Clone)]
struct Destination {
    task_id: String,
    revision: Counter,
    git: Option<PreparedCheckout>,
}

enum Stage {
    Choose,
    ReadTask(Box<Card>, bool),
    Outdated,
    Created(OperationId),
    Accepted(Receipt),
    Review(Review),
    Refresh(git::Plan),
    Preparing(git::Plan, git::Prepare),
    Ready(Destination),
    Preview(
        context::ContextPreview,
        context::ContextPlan,
        bool,
        Destination,
    ),
    Submitted(OperationId, String, bool, Counter),
    Done(Receipt, bool),
}

pub(super) fn reconnect_message(pending: bool, ru: bool) -> &'static str {
    match (pending, ru) {
        (true, true) => "Связь потеряна. Для сверки нужен новый доступ.",
        (true, false) => "Connection lost. Grant access again to check the receipt.",
        (false, true) => "Просмотр не подтверждён. Запросите доступ и повторите просмотр.",
        (false, false) => "Preview not verified. Request access and preview again.",
    }
}

impl Flow {
    fn pending_write(&self) -> bool {
        matches!(
            self.stage,
            Stage::Created(_) | Stage::Submitted(..) | Stage::Preparing(..)
        )
    }

    pub(super) fn import_target(&self, snapshot: &Snapshot) -> Option<String> {
        let (Stage::Ready(ready) | Stage::Preview(_, _, _, ready)) = &self.stage else {
            return None;
        };
        snapshot
            .view
            .tasks
            .iter()
            .find(|card| {
                card.task_id == ready.task_id
                    && card.revision.0 == ready.revision.0
                    && !card.archived
            })
            .map(|card| card.task_id.clone())
    }
    pub(super) fn allows_check(&self) -> bool {
        matches!(&self.stage, Stage::Ready(ready) if ready.git.as_ref().is_none_or(|target|target.mode!="isolated"))
    }
    fn sources_id(&self) -> Option<&str> {
        match &self.stage {
            Stage::Ready(ready) | Stage::Preview(_, _, _, ready) => Some(&ready.task_id),
            _ => None,
        }
    }

    fn read_task(&mut self) -> Result<()> {
        let Stage::ReadTask(card, read_original) = &self.stage else {
            anyhow::bail!("No task selected")
        };
        let stand = self
            .stand
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("No session"))?;
        let read_original = *read_original;
        self.stage = {
            let (mode, original, prepared) = stand.open_task(
                card,
                (!read_original).then_some(self.prompt.as_str()),
                self.rules.rules_revision,
            )?;
            ensure!(
                safe_text(&original) && original.len() <= 16384,
                "Task instructions unavailable"
            );
            self.prompt = original;
            let id = card.task_id.clone();
            if let Some(target) = prepared {
                ensure!(self.rules.git.is_some(), "Incompatible rules");
                Stage::Ready(Destination {
                    task_id: id,
                    revision: card.revision,
                    git: Some(target),
                })
            } else if let Some(mode) = mode {
                let review = stand.preview(
                    id.clone(),
                    self.rules.rules_revision,
                    format!("review/task-{id}"),
                )?;
                ensure!(
                    review.plan().mode == mode
                        && review.plan().expected_revision.0 == card.revision.0,
                    "Task changed"
                );
                Stage::Review(review)
            } else {
                ensure!(self.rules.git.is_none(), "Incompatible rules");
                Stage::Ready(Destination {
                    task_id: id,
                    revision: card.revision,
                    git: None,
                })
            }
        };
        Ok(())
    }

    fn perform(
        &mut self,
        action: Action,
        draft: &ContextDraft,
        home: &Path,
        operation: OperationId,
        validate: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let stand = self
            .stand
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Git request completed"))?;
        if matches!(self.stage, Stage::ReadTask(..))
            && (action == Action::Refresh || (self.reconnect && action == Action::Reauthorize))
        {
            if self.reconnect {
                stand.renew(home, operation, || {})?;
                self.reconnect = false;
            }
            self.rules = stand.rules()?;
            return self.read_task();
        }
        if action == Action::Reauthorize
            && self.reconnect
            && matches!(self.stage, Stage::Created(_) | Stage::Submitted(..))
        {
            stand.renew(home, operation, || {})?;
            self.reconnect = false;
            return self.perform(
                Action::Lookup,
                draft,
                home,
                OperationId(Uuid::new_v4()),
                validate,
            );
        }
        if action == Action::Reauthorize
            && self.reconnect
            && !matches!(self.stage, Stage::Preparing(..))
        {
            stand.renew(home, operation, || {})?;
            let current = stand.rules()?;
            let changed = !context_preview::same_rules(&self.rules, &current);
            let incompatible = self.rules.git != current.git
                || self.rules.isolate_new_tasks != current.isolate_new_tasks;
            self.rules = current;
            self.reconnect = false;
            self.stage = match &self.stage {
                Stage::Ready(ready) | Stage::Preview(_, _, _, ready) => {
                    if incompatible {
                        self.stage = Stage::Outdated;
                        anyhow::bail!("Incompatible rules");
                    }
                    Stage::Ready(ready.clone())
                }
                Stage::Review(review) => Stage::Refresh(review.plan().clone()),
                _ => return Ok(()),
            };
            ensure!(!changed, "Rules changed");
            return Ok(());
        }
        match (&self.stage, action) {
            (Stage::Review(review), Action::Refresh) => {
                self.stage = Stage::Refresh(review.plan().clone());
                self.perform(
                    Action::Refresh,
                    draft,
                    home,
                    OperationId(Uuid::new_v4()),
                    validate,
                )?;
            }
            (Stage::Refresh(plan), Action::Refresh) => {
                let rules = stand.rules()?;
                let refreshed = stand.preview(
                    plan.task_id.clone(),
                    rules.rules_revision,
                    plan.branch.clone(),
                )?;
                ensure!(
                    refreshed.plan().mode == plan.mode
                        && refreshed.plan().expected_revision.0 == plan.expected_revision.0,
                    "Task changed"
                );
                self.rules = rules;
                self.stage = Stage::Review(refreshed);
            }
            (Stage::Choose, Action::Shared | Action::Isolated | Action::Workspace) => {
                let rules = stand.rules()?;
                if !context_preview::same_rules(&self.rules, &rules) {
                    self.rules = rules;
                    anyhow::bail!("Rules changed");
                }
                self.stage = Stage::Created(operation.clone());
                let receipt = stand
                    .create(
                        self.title.clone(),
                        self.prompt.clone(),
                        match action {
                            Action::Shared => Some(git::Mode::Shared),
                            Action::Isolated => Some(git::Mode::Isolated),
                            _ => None,
                        },
                        &self.rules,
                        operation,
                    )
                    .inspect_err(|error| {
                        if error.is::<agent_hub::client::git_preview::RefreshRequired>() {
                            self.stage = Stage::Choose;
                        }
                    })?;
                self.review(receipt)?;
            }
            (Stage::Accepted(receipt), Action::Refresh) => self.review(receipt.clone())?,
            (Stage::Created(id), Action::Lookup) => {
                let first = stand.lookup(id.clone())?;
                let receipt = stand.lookup(id.clone())?;
                ensure!(first.task.task_id == receipt.task.task_id, "Wrong task");
                self.review(receipt)?;
            }
            (Stage::Review(_), Action::Prepare) => {
                let Stage::Review(review) = std::mem::replace(&mut self.stage, Stage::Choose)
                else {
                    anyhow::bail!("Review required")
                };
                let plan = review.plan().clone();
                self.stage = Stage::Refresh(plan.clone());
                let request = stand.confirm(review, operation)?;
                self.stage = Stage::Preparing(plan, request);
                self.perform(
                    Action::Status,
                    draft,
                    home,
                    OperationId(Uuid::new_v4()),
                    validate,
                )?;
            }
            (Stage::Preparing(plan, request), Action::Reauthorize) if self.reconnect => {
                let request = stand.reauthorize(home, request, operation, || {})?;
                self.stage = Stage::Preparing(plan.clone(), request);
                self.reconnect = false;
                self.perform(
                    Action::Status,
                    draft,
                    home,
                    OperationId(Uuid::new_v4()),
                    validate,
                )?;
            }
            (Stage::Preparing(plan, request), Action::Status) => {
                let ready = stand.reconcile(request)?;
                if ready.state != git::State::Ready {
                    if matches!(ready.state, git::State::Failed | git::State::Interrupted) {
                        let mut plan = plan.clone();
                        plan.expected_revision = ready.revision;
                        self.stage = Stage::Refresh(plan);
                    }
                    anyhow::bail!(
                        "{:?} {}",
                        ready.state,
                        ready.reason.as_deref().unwrap_or_default()
                    )
                }
                let target = stand.bind_ready(plan, &ready)?;
                self.stage = Stage::Ready(Destination {
                    task_id: ready.task_id.clone(),
                    revision: ready.revision,
                    git: Some(target),
                });
            }
            (Stage::Ready(ready), Action::Preview(queue)) => {
                let current = stand.rules()?;
                if !context_preview::same_rules(&self.rules, &current) {
                    ensure!(
                        self.rules.git == current.git
                            && self.rules.isolate_new_tasks == current.isolate_new_tasks,
                        "Incompatible rules"
                    );
                    self.stage = Stage::Ready(ready.clone());
                    self.rules = current;
                    anyhow::bail!("Rules changed");
                }
                let expected = execution_text(
                    &self.rules,
                    self.profile.as_ref(),
                    &self.prompt,
                    draft,
                    stand.working(),
                )?;
                ensure!(
                    expected.len() <= crate::context::LIMIT,
                    "{}",
                    crate::context::TOO_LONG
                );
                let query = stand.context_query(
                    ready.task_id.clone(),
                    ready.revision,
                    self.rules.rules_revision,
                    draft
                        .fragments
                        .iter()
                        .map(|fragment| fragment.source.clone())
                        .collect(),
                )?;
                let (query, result) = stand.prepared_preview(
                    ready.git.as_ref(),
                    query,
                    queue,
                    self.profile.as_ref(),
                    || {
                        if let Some(path) = draft.stale_file() {
                            anyhow::bail!("Source changed: {path}")
                        }
                        validate()
                    },
                )?;
                ensure!(
                    result.plan.prompt == expected
                        && context_preview::same_rules(&self.rules, &result.context.rules),
                    "Prompt changed"
                );
                self.stage = Stage::Preview(query, result, queue, ready.clone());
            }
            (Stage::Preview(query, plan, queued, ready), Action::Confirm(queue))
                if *queued == queue =>
            {
                ensure!(
                    draft
                        .execution_lines(stand.working())
                        .map_err(anyhow::Error::msg)?
                        == query
                            .sources
                            .iter()
                            .map(|source| source.line())
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| anyhow::anyhow!("Invalid source"))?,
                    "Source changed"
                );
                let current = stand.rules()?;
                if !context_preview::same_rules(&self.rules, &current) {
                    self.stage = Stage::Ready(ready.clone());
                    anyhow::bail!("Rules changed");
                }
                if let Some(path) = draft.stale_file() {
                    self.stage = Stage::Ready(ready.clone());
                    anyhow::bail!("Source changed: {path}");
                }
                if let Err(error) = stand
                    .check_ready(
                        ready.git.as_ref(),
                        query,
                        plan,
                        queue,
                        self.profile.as_ref(),
                    )
                    .and_then(|_| validate())
                {
                    self.stage = Stage::Ready(ready.clone());
                    return Err(error);
                }
                let task = query.task_id.clone();
                let query = query.clone();
                let plan = plan.clone();
                let refresh = Stage::Ready(ready.clone());
                let revision = query.expected_revision;
                if let Some(records) = &self.remote_starts {
                    records.insert(RemoteStart {
                        profile: home.to_owned(),
                        root: PathBuf::from(stand.root()),
                        task: task.clone(),
                        revision,
                        queue,
                        git_access: stand.git_access(),
                        operation: operation.clone(),
                    })?;
                }
                self.stage = Stage::Submitted(operation.clone(), task.clone(), queue, revision);
                let receipt = match stand.launch(
                    query,
                    &plan,
                    queue,
                    self.profile.as_ref(),
                    operation.clone(),
                ) {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        if error.is::<agent_hub::client::git_preview::RefreshRequired>() {
                            if let Some(records) = &self.remote_starts {
                                records.remove(&operation)?;
                            }
                            self.stage = refresh;
                        }
                        return Err(error);
                    }
                };
                stand.verify_launch(&receipt, &task, &operation, revision, queue)?;
                self.stage = Stage::Done(receipt, queue);
            }
            (Stage::Submitted(id, task, queue, revision), Action::Lookup) => {
                let receipt = stand.lookup(id.clone())?;
                stand.verify_launch(&receipt, task, id, *revision, *queue)?;
                self.stage = Stage::Done(receipt, *queue);
            }
            _ => anyhow::bail!("Review required"),
        }
        Ok(())
    }

    fn review(&mut self, receipt: Receipt) -> Result<()> {
        let stand = self
            .stand
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Git request completed"))?;
        ensure!(
            receipt.task.title == self.title && !receipt.task.archived,
            "Wrong creation"
        );
        self.stage = Stage::Accepted(receipt.clone());
        let rules = stand.rules()?;
        if !context_preview::same_rules(&self.rules, &rules) {
            self.rules = rules;
            anyhow::bail!("Rules changed");
        }
        let id = receipt.task.task_id;
        if !stand.git_access() {
            ensure!(rules.git.is_none(), "Incompatible rules");
            self.stage = Stage::Ready(Destination {
                task_id: id,
                revision: receipt.task.revision,
                git: None,
            });
            return Ok(());
        }
        let review = stand.preview(
            id.clone(),
            rules.rules_revision,
            format!("review/task-{id}"),
        )?;
        ensure!(
            review.plan().expected_revision.0 == receipt.task.revision.0,
            "Task changed"
        );
        self.stage = Stage::Review(review);
        Ok(())
    }
}

impl Board {
    pub(in crate::subscription) fn git_pending(&self) -> bool {
        self.contexts.followup.iter().any(|scope| scope.accepted)
            || self.git_in_flight
            || self.git.as_ref().is_some_and(|flow| {
                matches!(
                    flow.stage,
                    Stage::Created(_) | Stage::Preparing(..) | Stage::Submitted(..)
                )
            })
    }

    pub(in crate::subscription) fn restore_git(
        &mut self,
        previous: &Entity<Self>,
        snapshot: &Snapshot,
        cx: &mut Context<Self>,
    ) {
        let Some(home) = self.git_home(cx) else {
            return;
        };
        if self
            .source
            .read(cx)
            .permission(cx)
            .is_none_or(|(selection, _)| {
                !selection.canonical_root.to_str().is_some_and(|root| {
                    agent_hub::client::agent_hub::matches_root(&snapshot.project.actual_root, root)
                })
            })
            || !snapshot.project.confirmed
        {
            return;
        }
        let endpoint = self.working_endpoint(cx);
        previous.update(cx, |old, cx| {
            if !old.git_pending() || !self.can_restore(old.endpoint_at_open.as_ref(), cx) {
                return;
            }
            for mut scope in std::mem::take(&mut old.contexts.followup) {
                if scope
                    .project
                    .matches(Path::new(&snapshot.project.canonical_root))
                {
                    scope.origin = None;
                    scope.retry = scope.accepted;
                    scope.proved_run = None;
                    self.contexts.followup.push(scope);
                }
            }
            if old.git.as_ref().is_some_and(|flow| {
                flow.stand
                    .as_ref()
                    .is_some_and(|stand| stand.matches_project(&home, &snapshot.project))
            }) && let Some(mut flow) = old.git.take()
            {
                if let Some(endpoint) = endpoint.filter(Endpoint::is_remote)
                    && !flow
                        .stand
                        .as_mut()
                        .is_some_and(|stand| stand.replace_remote(endpoint).is_ok())
                {
                    return;
                }
                let mut choice = old.contexts.choice.take();
                if let Some(choice) = &mut choice {
                    choice.scope = crate::context::DraftKey::new(&snapshot.project, "");
                }
                flow.reconnect = true;
                flow.error = None;

                self.git = Some(flow);
                self.contexts.choice = choice;
                self.editing = true;
            }
        });
    }

    pub(super) fn can_restore(&self, previous: Option<&Endpoint>, cx: &App) -> bool {
        match (previous, self.working_endpoint(cx)) {
            (Some(old), Some(current)) => old.same_profile(&current),
            (None, None) => self.source.read(cx).working_selection(cx).is_none(),
            _ => false,
        }
    }
    pub(super) fn working_endpoint(&self, cx: &App) -> Option<Endpoint> {
        let source = self.source.read(cx);
        let selection = source.working_selection(cx)?;
        source.endpoint(&selection, cx).log_err()
    }
    pub(super) fn git_home(&self, cx: &App) -> Option<PathBuf> {
        let (selection, _) = self.source.read(cx).permission(cx)?;
        if selection.machine != "local" {
            return self
                .working_endpoint(cx)
                .map(|endpoint| endpoint.profile_path().to_path_buf());
        }
        let home = Path::new(&selection.profile);
        if self.source.read(cx).working_selection(cx).is_some() {
            return Some(home.to_owned());
        }
        (cfg!(feature = "git-context-test")
            && selection.canonical_root == home.join("repo")
            && home.join("git-stand").is_file())
        .then(|| home.to_owned())
    }
    pub(super) fn pending_remote_start(
        &self,
        snapshot: &Snapshot,
        cx: &App,
    ) -> Option<RemoteStart> {
        if self.git.is_some()
            || !snapshot.writable
            || !snapshot.project.confirmed
            || snapshot.project.canonical_root != snapshot.project.actual_root
        {
            return None;
        }
        let endpoint = self.working_endpoint(cx).filter(Endpoint::is_remote)?;
        self.source.read(cx).remote_starts.find(
            endpoint.profile_path(),
            Path::new(&snapshot.project.actual_root),
        )
    }
    pub(super) fn remote_check_label(cx: &App) -> &'static str {
        if matches!(UiLanguage::current(cx), UiLanguage::Russian) {
            "Запросить доступ и проверить квитанцию"
        } else {
            "Request access and check receipt"
        }
    }
    pub(super) fn git_action(
        &mut self,
        action: Action,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Action::Profile(selected) = action {
            if let Some(flow) = &mut self.git
                && matches!(flow.stage, Stage::Ready(_))
                && flow.stand.as_ref().is_some_and(Stand::supports_profiles)
            {
                let profile = selected.and_then(|index| {
                    self.source
                        .read(cx)
                        .settings
                        .rule_profiles
                        .as_ref()?
                        .iter()
                        .nth(index)
                        .map(|(name, text)| context::RuleProfile {
                            name: name.clone(),
                            text: text.clone(),
                        })
                });
                if selected.is_none()
                    || profile.as_ref().is_some_and(|profile| {
                        profile.prefix().is_ok()
                            && safe_text(&profile.text)
                            && safe_text(&profile.name)
                    })
                {
                    flow.profile = profile;
                    cx.notify();
                }
            }
            return;
        }
        if let Action::ForgetOrigin(index) = action {
            if self
                .contexts
                .followup
                .get(index)
                .is_some_and(|scope| scope.retry)
            {
                self.contexts.followup.remove(index);
                cx.notify();
            }
            return;
        }
        if let Action::VerifyOrigin(index) = action {
            if let Some(scope) = self.contexts.followup.get_mut(index)
                && scope.retry
                && scope.accepted
                && snapshot.project.confirmed
                && scope
                    .project
                    .matches(Path::new(&snapshot.project.canonical_root))
            {
                scope.retry = false;
                scope.manual = true;
                cx.notify();
            }
            return;
        }
        if let Action::Agent(index, explicit) = action {
            if let Some(flow) = &mut self.git
                && matches!(flow.stage, Stage::Choose)
                && let Some(stand) = &mut flow.stand
            {
                flow.error = stand
                    .choose(index, explicit)
                    .err()
                    .map(|error| error.to_string());
                cx.notify();
            }
            return;
        }
        if action == Action::FinishManual {
            let Some(flow) = &self.git else { return };
            if !flow.evicted && !flow.unknown {
                return;
            }
            if let (Some(records), Stage::Submitted(id, ..)) = (&flow.remote_starts, &flow.stage) {
                if records.remove(id).log_err().is_none() {
                    return;
                }
            }
        }
        if matches!(action, Action::Exit | Action::FinishManual) {
            self.contexts.followup.retain(|scope| scope.accepted);
            self.git = None;
            self.contexts.primary = None;
            self.contexts.omit_primary = false;
            self.contexts.edit_git = false;
            self.contexts.choice = None;
            self.editing = false;
            cx.notify();
            return;
        }
        let Some(home) = self.git_home(cx) else {
            return;
        };
        if matches!(action, Action::EditSources | Action::ToggleSelection) {
            if let Some(flow) = &mut self.git {
                if let Stage::Preview(_, _, _, ready) = &flow.stage {
                    flow.stage = Stage::Ready(ready.clone());
                }
                if matches!(flow.stage, Stage::Ready(..)) {
                    if action == Action::ToggleSelection {
                        self.contexts.omit_primary = !self.contexts.omit_primary
                    } else {
                        if self.contexts.primary.is_none()
                            && let Some(choice) = &self.contexts.choice
                        {
                            self.contexts.primary = Some(context_preview::FieldsPair::new(
                                Some(&choice.fragment),
                                window,
                                cx,
                            ));
                        }
                        self.contexts.edit_git = !self.contexts.edit_git;
                    }
                    flow.error = None;
                    cx.notify();
                }
            }
            return;
        }
        if action == Action::ReplaceSelection {
            let fragment = match self.selection_fragment(snapshot, cx) {
                Ok(fragment) => fragment,
                Err(message) => {
                    self.message = Some(message);
                    cx.notify();
                    return;
                }
            };
            if let Some(choice) = &mut self.contexts.choice
                && choice.scope == crate::context::DraftKey::new(&snapshot.project, "")
                && let Some(flow) = &mut self.git
                && flow.import_target(snapshot).is_some()
            {
                choice.fragment = fragment;
                self.contexts.primary = None;
                self.contexts.omit_primary = false;
                flow.error = None;
                self.message = None;
            } else {
                self.message = Some("Context changed. Review again");
            }
            cx.notify();
            return;
        }
        if let Action::RemoveFrame(index, frame) = action {
            if let Some(id) = self
                .git
                .as_ref()
                .and_then(|flow| flow.import_target(snapshot))
            {
                self.message = self.remove_frame(&id, index, frame, window, cx).err();
                cx.notify();
            }
            return;
        }
        if let Action::Exclude(index) = action {
            if let Some(id) = self
                .git
                .as_ref()
                .and_then(|flow| flow.import_target(snapshot))
            {
                self.exclude_git_source(&id, index);
                if let Some(flow) = &mut self.git {
                    flow.error = None;
                }
                cx.notify();
            }
            return;
        }
        let checking = matches!(
            action,
            Action::Lookup | Action::Status | Action::Reauthorize | Action::Refresh
        );
        let scope = crate::context::DraftKey::new(&snapshot.project, "");
        let primary = self.contexts.choice.as_ref();
        if primary.is_none() && !snapshot.configured_context
            || primary.is_some_and(|choice| {
                choice.scope != scope
                    || (!checking
                        && !self.contexts.omit_primary
                        && !self.target_current(choice, snapshot, cx))
            })
        {
            if let Some(flow) = &mut self.git {
                if let Stage::Preview(_, _, _, ready) = &flow.stage {
                    flow.stage = Stage::Ready(ready.clone());
                }
                flow.error = Some("Context changed".into());
            }
            self.message = Some("Context changed. Review again");
            cx.notify();
            return;
        };
        let mut draft = ContextDraft::default();
        if let Some(choice) = primary.filter(|_| !checking && !self.contexts.omit_primary) {
            draft.fragments.push(
                self.contexts
                    .primary
                    .as_ref()
                    .map(|field| field.fragment(0, cx))
                    .unwrap_or_else(|| choice.fragment.clone()),
            );
        }
        if !checking && let Some(id) = self.git.as_ref().and_then(Flow::sources_id) {
            let extras = self.contexts.input(id, cx);
            if !extras.fragments.is_empty() && !self.sources_current(snapshot, id, cx) {
                let changed = extras
                    .fragments
                    .iter()
                    .filter(|fragment| !self.source_current(snapshot, fragment, cx))
                    .map(|fragment| fragment.path())
                    .collect::<Vec<_>>()
                    .join(", ");
                if let Some(flow) = &mut self.git {
                    if let Stage::Preview(_, _, _, ready) = &flow.stage {
                        flow.stage = Stage::Ready(ready.clone());
                    }
                    flow.error = Some(format!("Source changed: {changed}"));
                }
                self.message = Some("Context changed. Review again");
                cx.notify();
                return;
            }
            draft.fragments.extend(extras.fragments);
        }
        let read_original = self.git.is_none()
            && action == Action::Access
            && self.card(snapshot).is_some_and(|card| {
                can_request_git(snapshot, card) && !allowed(card, "tasks.edit")
            });
        let (title, prompt) = match &self.git {
            Some(flow) => (flow.title.clone(), flow.prompt.clone()),
            None => (self.title.read(cx).text(cx), self.prompt.read(cx).text(cx)),
        };
        if !checking
            && (!safe_text(&title)
                || (!read_original && !safe_text(&prompt))
                || draft.execution_lines(snapshot.configured_context).is_err()
                || title.len() > 256
                || prompt.len() > 16384)
        {
            self.message = Some("Check task instructions for empty text or private data");
            cx.notify();
            return;
        }
        let has_selection = primary.is_some();
        let operation = OperationId(Uuid::new_v4());
        let (sender, receiver) =
            futures::channel::oneshot::channel::<std::sync::mpsc::SyncSender<bool>>();
        if matches!(action, Action::Preview(_) | Action::Confirm(_)) {
            let Some(id) = self
                .git
                .as_ref()
                .and_then(|flow| flow.import_target(snapshot))
            else {
                if let Some(flow) = &mut self.git {
                    flow.stage = Stage::Outdated;
                    flow.error = Some("Context changed".into());
                }
                self.message = Some("Context changed. Review again");
                cx.notify();
                return;
            };
            if let Action::Confirm(_) = action
                && self.source.read(cx).project.read(cx).is_local()
                && let Some(Flow {
                    stage: Stage::Preview(query, plan, ..),
                    ..
                }) = &self.git
            {
                let id = query.task_id.clone();
                let root = plan.context.target.actual_root.clone();
                let branch = plan.context.target.branch.clone();
                if let Err(message) = self.track_sources(
                    &draft,
                    &id,
                    &root,
                    branch,
                    Some(operation.clone()),
                    snapshot,
                ) {
                    self.message = Some(message);
                    cx.notify();
                    return;
                }
            }
            let revision = snapshot
                .view
                .tasks
                .iter()
                .find(|card| card.task_id == id)
                .map(|card| card.revision.0);
            let lines = draft.execution_lines(snapshot.configured_context);
            cx.spawn(async move |this, cx| {
                let Ok(answer) = receiver.await else { return };
                let valid = this
                    .read_with(cx, |board, cx| {
                        let Some(snapshot) = board.snapshot(cx) else {
                            return false;
                        };
                        let choice = board.contexts.choice.as_ref();
                        if !snapshot.project.confirmed
                            || !(snapshot.context || snapshot.configured_context)
                            || board.source.read(cx).permission(cx).is_none()
                            || choice.is_some() != has_selection
                            || choice.is_some_and(|choice| choice.scope != scope)
                            || scope != crate::context::DraftKey::new(&snapshot.project, "")
                            || !snapshot.view.tasks.iter().any(|card| {
                                card.task_id == id
                                    && Some(card.revision.0) == revision
                                    && !card.archived
                            })
                        {
                            return false;
                        }
                        let mut current = board.contexts.input(&id, cx);
                        if !current.fragments.is_empty()
                            && !board.sources_current(&snapshot, &id, cx)
                        {
                            return false;
                        }
                        if let Some(choice) = choice.filter(|_| !board.contexts.omit_primary) {
                            if !board.target_current(choice, &snapshot, cx) {
                                return false;
                            }
                            current.fragments.insert(
                                0,
                                board
                                    .contexts
                                    .primary
                                    .as_ref()
                                    .map(|field| field.fragment(0, cx))
                                    .unwrap_or_else(|| choice.fragment.clone()),
                            );
                        }
                        lines.is_ok()
                            && current.execution_lines(snapshot.configured_context) == lines
                    })
                    .unwrap_or(false);
                if answer.send(valid).is_err() {
                    log::debug!("Context review expired")
                }
            })
            .detach();
        }
        let root = PathBuf::from(&snapshot.project.canonical_root);
        let restore = if action == Action::Reauthorize && self.git.is_none() {
            let Some(start) = self.pending_remote_start(snapshot, cx) else {
                return;
            };
            Some(start)
        } else {
            None
        };
        let working = if (restore.is_some()
            || matches!(action, Action::Access | Action::WorkspaceAccess))
            && snapshot.configured_context
        {
            self.working_endpoint(cx)
        } else {
            None
        };
        let remote_starts = working
            .as_ref()
            .filter(|endpoint| endpoint.is_remote())
            .map(|_| self.source.read(cx).remote_starts.clone());
        let existing = if restore.is_none()
            && self.git.is_none()
            && snapshot.configured_context
            && self.selected.is_some()
        {
            let Some(card) = self.card(snapshot) else {
                return self.notify_stale_choice(cx);
            };
            if card.opinion_of.is_some()
                || self.action != super::Action::Start
                || (!read_original && !self.show_prompt(snapshot))
                || self.unsaved_task(card, cx).is_some()
            {
                self.message = Some("Context changed. Review again");
                cx.notify();
                return;
            }
            Some(card.clone())
        } else {
            None
        };
        let state = self.git.take();
        self.git_in_flight = state.is_some();
        self.busy = true;
        self.route.scroll.set_offset(Default::default());
        let job = cx.background_spawn(async move {
            if let Some(mut flow) = state {
                let mut sender = Some(sender);
                let error = flow
                    .perform(action, &draft, &home, operation, &mut || {
                        let (reply, result) = std::sync::mpsc::sync_channel(1);
                        ensure!(
                            sender
                                .take()
                                .is_some_and(|sender| sender.send(reply).is_ok())
                                && result.recv_timeout(std::time::Duration::from_secs(3))
                                    == Ok(true),
                            "Context changed"
                        );
                        Ok(())
                    })
                    .err();
                flow.unknown = matches!(action, Action::Lookup | Action::Reauthorize)
                    && error.as_ref().is_some_and(|error| {
                        error.is::<agent_hub::client::git_preview::UnknownReceipt>()
                    });
                flow.evicted = error
                    .as_ref()
                    .is_some_and(|error| error.is::<agent_hub::client::git_preview::Evicted>());
                flow.reconnect |= error
                    .as_ref()
                    .is_some_and(agent_hub::client::git_preview::needs_access);
                flow.checkout_unavailable = error
                    .as_ref()
                    .is_some_and(|error| error.is::<CheckoutUnavailable>());
                flow.error = error.map(|error| format!("{error:#}"));
                return Ok(flow);
            }
            if let Some(start) = restore {
                ensure!(
                    remote_starts.is_some() && start.profile == home && start.root == root,
                    "SSH profile changed"
                );
                let mut stand = request(working, &home, &root, start.git_access)?;
                let rules = stand.rules()?;
                let (stage, error, evicted, unknown) = match stand.lookup(start.operation.clone()) {
                    Ok(receipt) => {
                        stand.verify_launch(
                            &receipt,
                            &start.task,
                            &start.operation,
                            start.revision,
                            start.queue,
                        )?;
                        (Stage::Done(receipt, start.queue), None, false, false)
                    }
                    Err(error) => {
                        let evicted = error.is::<agent_hub::client::git_preview::Evicted>();
                        let unknown = error.is::<agent_hub::client::git_preview::UnknownReceipt>();
                        if !evicted && !unknown {
                            return Err(error);
                        }
                        (
                            Stage::Submitted(
                                start.operation,
                                start.task,
                                start.queue,
                                start.revision,
                            ),
                            Some(error.to_string()),
                            evicted,
                            unknown,
                        )
                    }
                };
                return Ok(Flow {
                    profile: None,
                    remote_starts,
                    stand: Some(stand),
                    rules,
                    title: String::new(),
                    prompt: String::new(),
                    stage,
                    error,
                    reconnect: false,
                    evicted,
                    unknown,
                    checkout_unavailable: false,
                });
            }
            ensure!(
                matches!(action, Action::Access | Action::WorkspaceAccess),
                "Access required"
            );
            let mut stand = request(working, &home, &root, action == Action::Access)?;
            let rules = stand.rules()?;
            let mut flow = Flow {
                profile: None,
                remote_starts,
                stand: Some(stand),
                rules,
                title,
                prompt,
                stage: Stage::Choose,
                error: None,
                reconnect: false,
                evicted: false,
                unknown: false,
                checkout_unavailable: false,
            };
            if let Some(card) = existing {
                flow.stage = Stage::ReadTask(Box::new(card), read_original);
                if let Err(error) = flow.read_task() {
                    flow.reconnect = agent_hub::client::git_preview::needs_access(&error);
                    flow.checkout_unavailable = error.is::<CheckoutUnavailable>();
                    flow.error = Some(format!("{error:#}"));
                }
            }
            Ok::<_, anyhow::Error>(flow)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.git_in_flight = false;
                match result {
                    Ok(mut flow) => {
                        if let Stage::Done(receipt, _) = &flow.stage {
                            if this.snapshot(cx).is_none() {
                                return;
                            }
                            if let Some(records) = &flow.remote_starts {
                                records.remove(&receipt.operation_id).log_err();
                            }
                            this.accept_sources(receipt);
                            if let Some(scope) = this.contexts.followup.iter_mut().find(|scope| {
                                scope.operation == receipt.operation_id
                                    && scope.task == receipt.task.task_id
                            }) {
                                scope.origin = flow.stand.take();
                            }
                        }
                        if !matches!(flow.stage, Stage::Submitted(..)) {
                            this.contexts.followup.retain(|scope| scope.accepted);
                        }
                        this.git = Some(flow);
                    }
                    Err(error) => {
                        log::warn!("Git access: {error:#}");
                        this.message = Some(if error.is::<AccessRefused>() {
                            "No write access"
                        } else {
                            UNVERIFIED_TASK
                        });
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    pub(super) fn git_form(
        &self,
        route: &mut Route<Control>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut body = v_flex().gap_2();
        let Some(flow) = &self.git else { return body };
        let ru = matches!(UiLanguage::current(cx), UiLanguage::Russian);
        let mut actions = vec![];
        if !flow.reconnect {
            body = body
                .child(Label::new(flow.title.clone()))
                .child(Label::new(flow.prompt.clone()));
        }
        if let Some(stand) = &flow.stand
            && stand.working()
        {
            if let Stage::Preview(_, plan, ..) = &flow.stage {
                let provider = plan
                    .plan
                    .provider
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| UiLanguage::label(cx, "Provider unknown"));
                body = body.child(Label::new(format!("{} · {provider}", plan.plan.agent)));
            } else if let Some(agent) = stand.selected() {
                let model = stand.selected_model().unwrap_or(if ru {
                    "из настроек проекта"
                } else {
                    "Project default"
                });
                let mode = selected_mode(agent.mode.as_deref(), ru);
                body = body
                    .child(Label::new(format!("{} · {model} · {mode}", agent.backend)))
                    .child(
                        Label::new(UiLanguage::label(
                            cx,
                            "Review the network and approval policy in the final preview.",
                        ))
                        .color(Color::Warning),
                    );
            }
        }
        if let Some(error) = &flow.error {
            if error.contains(NO_SOURCE_PROTECTION) {
                body = body.child(
                    div()
                        .text_sm()
                        .child(UiLanguage::label(cx, NO_SOURCE_PROTECTION)),
                );
            } else if let Some(path) = error.strip_prefix("Source changed: ") {
                body = body.child(
                    Label::new(format!(
                        "{} · {path}",
                        UiLanguage::label(cx, "Context changed. Review again")
                    ))
                    .color(Color::Error),
                );
            }
            let message = if error.contains("Source changed: ") {
                if ru {
                    "Исключите изменённый файл и добавьте его заново."
                } else {
                    "Exclude the changed file and add it again."
                }
            } else if error.contains("Git status result_evicted") {
                if ru {
                    "Квитанция подтверждена, но результат подготовки Git больше не хранится."
                } else {
                    "Receipt verified. The Git preparation result is no longer available."
                }
            } else if error.contains("AccessDenied") {
                UiLanguage::label(cx, "No write access")
            } else if matches!(flow.stage, Stage::ReadTask(..)) && !flow.reconnect {
                if flow.checkout_unavailable {
                    UiLanguage::label(
                        cx,
                        "Working copy changed or unavailable. Check the files and read the task again.",
                    )
                } else {
                    UiLanguage::label(
                        cx,
                        "Could not verify the task or working copy. Check Hub compatibility and reopen the task.",
                    )
                }
            } else if error.contains("Context changed") {
                UiLanguage::label(cx, "Context changed. Review again")
            } else if error.contains("Refresh Git preview") && error.contains("LimitExceeded") {
                if ru {
                    "Hub отклонил запись из-за лимита. Проверьте задачу."
                } else {
                    "Hub rejected the write due to a limit. Check the task."
                }
            } else if error.contains(crate::context::TOO_LONG) || error.contains("LimitExceeded") {
                UiLanguage::label(cx, crate::context::TOO_LONG)
            } else if error.contains("Incompatible rules") {
                if ru {
                    "Изменились условия подготовки копии. Вернитесь к задаче."
                } else {
                    "Checkout requirements changed. Return to the task."
                }
            } else if error.contains("Rules changed") || error.contains("StaleRules") {
                UiLanguage::label(cx, "Rules changed. Preview again")
            } else if error.contains("Busy") {
                if ru {
                    "Копия занята. Повторите просмотр после освобождения."
                } else {
                    "Workspace busy. Preview again when available."
                }
            } else if error.contains("Interrupted") {
                if ru {
                    "Подготовка прервана. Обновите просмотр Git."
                } else {
                    "Preparation interrupted. Refresh the Git preview."
                }
            } else if flow.unknown {
                if ru {
                    "Результат неизвестен. Сверьте задачу вручную перед завершением проверки. Не повторяйте запуск."
                } else {
                    "Outcome unknown. Check the task manually before finishing review. Do not start it again."
                }
            } else if flow.evicted {
                if ru {
                    "Квитанция больше не хранится. Вернитесь к списку и проверьте задачу."
                } else {
                    "Receipt expired. Return to the list and check the task."
                }
            } else if error.contains("fetch_failed") {
                if ru {
                    "Не удалось получить изменения. Проверьте доступ к репозиторию."
                } else {
                    "Fetch failed. Check repository access."
                }
            } else if flow.reconnect {
                reconnect_message(flow.pending_write(), ru)
            } else if matches!(flow.stage, Stage::Ready(..) | Stage::Refresh(_)) {
                if ru {
                    "Данные изменились. Обновите просмотр задачи."
                } else {
                    "Data changed. Refresh the task preview."
                }
            } else {
                if ru {
                    "Результат не подтверждён. Проверьте доступ и состояние задачи."
                } else {
                    "Result unconfirmed. Check access and task status."
                }
            };
            body = body.child(Label::new(message).color(Color::Error));
        }
        if flow.evicted || flow.unknown {
            body = body.child(route.button(
                Control::Git(Action::FinishManual),
                Button::new(
                    "finish-evicted",
                    UiLanguage::label(cx, "Finish manual review"),
                ),
                window,
                cx,
            ));
        }
        if flow.evicted {
            return body;
        }
        if flow.reconnect && !flow.pending_write() {
            let name = if ru {
                "Запросить доступ Git заново"
            } else {
                "Request Git access again"
            };
            return body
                .child(route.button(
                    Control::Git(Action::Reauthorize),
                    Button::new("renew-git", name),
                    window,
                    cx,
                ))
                .child(route.button(
                    Control::Git(Action::Exit),
                    Button::new("exit-git", UiLanguage::label(cx, "Back to tasks")),
                    window,
                    cx,
                ));
        }
        match &flow.stage {
            Stage::ReadTask(..) => actions.push((
                Action::Refresh,
                if ru {
                    "Перечитать задачу и проверить копию"
                } else {
                    "Read task and verify checkout again"
                },
            )),
            Stage::Outdated => {
                body = body.child(Label::new(if ru {
                    "Редакция задачи изменилась. Откройте актуальную карточку."
                } else {
                    "The task revision changed. Open the current task card."
                }));
            }
            Stage::Choose => {
                body = body.child(Label::new(super::creation_rules_label(
                    flow.rules.rules_revision.0,
                    &flow.rules.text,
                    ru,
                )));
                if let Some(stand) = &flow.stand
                    && stand.working()
                {
                    if let Some(reason) = stand.launch_restriction(&flow.rules) {
                        body = body.child(div().text_sm().child(UiLanguage::label(cx, reason)));
                    } else if !stand.agents().is_empty() {
                        let description = if flow.rules.workflow.is_some() {
                            "Launch preview includes one Workflow command. Check the command and agent permissions before confirming."
                        } else {
                            "No Workflow command is configured. Review agent permissions before confirming."
                        };
                        body =
                            body.child(div().text_sm().child(UiLanguage::label(cx, description)));
                    }
                    for (backend, reason) in stand.unavailable_agents() {
                        body = body.child(
                            div()
                                .text_sm()
                                .child(format!("{backend} · {}", UiLanguage::label(cx, reason))),
                        );
                    }
                    body = body.child(Label::new(if stand.agents().is_empty() {
                        if ru {
                            "Нет доступных исполнителей"
                        } else {
                            "No available agents"
                        }
                    } else if ru {
                        "Выберите исполнителя"
                    } else {
                        "Choose an agent"
                    }));
                    for (index, agent) in stand.agents().iter().enumerate() {
                        body = body.child(route.button(
                            Control::Git(Action::Agent(index, false)),
                            Button::new(("git-agent", index), agent.backend.clone()).toggle_state(
                                stand.selected().is_some_and(|selected| {
                                    selected.backend == agent.backend && !stand.explicit_model()
                                }),
                            ),
                            window,
                            cx,
                        ));
                        if let Some(model) = &agent.model {
                            body = body.child(
                                route.button(
                                    Control::Git(Action::Agent(index, true)),
                                    Button::new(
                                        ("explicit-model", index),
                                        format!("{} · {model}", agent.backend),
                                    )
                                    .toggle_state(
                                        stand.explicit_model()
                                            && stand
                                                .selected()
                                                .is_some_and(|item| item.backend == agent.backend),
                                    ),
                                    window,
                                    cx,
                                ),
                            );
                        }
                    }
                }
                if flow
                    .stand
                    .as_ref()
                    .is_some_and(|stand| stand.git_access() != flow.rules.git.is_some())
                {
                    body = body.child(Label::new(if ru {
                        "Способ запуска не соответствует правилам проекта. Выберите другой доступ."
                    } else {
                        "Execution mode differs from project rules. Choose the matching access."
                    }));
                } else if flow
                    .stand
                    .as_ref()
                    .is_some_and(|stand| !stand.git_access() && stand.selected().is_some())
                {
                    actions.push((
                        Action::Workspace,
                        if ru {
                            "Создать без подготовки Git"
                        } else {
                            "Create without Git preparation"
                        },
                    ));
                } else if flow
                    .stand
                    .as_ref()
                    .is_some_and(|stand| !stand.working() || stand.selected().is_some())
                {
                    if flow
                        .stand
                        .as_ref()
                        .is_some_and(|stand| stand.supports_mode(Some(git::Mode::Isolated)))
                    {
                        actions.push((
                            Action::Isolated,
                            if ru {
                                "Создать · отдельная копия"
                            } else {
                                "Create · isolated copy"
                            },
                        ));
                    }
                    if flow
                        .stand
                        .as_ref()
                        .is_some_and(|stand| stand.supports_mode(Some(git::Mode::Shared)))
                    {
                        actions.push((
                            Action::Shared,
                            if ru {
                                "Создать · общая копия"
                            } else {
                                "Create · shared copy"
                            },
                        ));
                    }
                }
            }
            Stage::Accepted(receipt) => {
                body = body.child(Label::new(format!(
                    "#{} · {}",
                    receipt.task.task_id,
                    super::creation_rules_label(flow.rules.rules_revision.0, &flow.rules.text, ru)
                )));
                actions.push((
                    Action::Refresh,
                    if ru {
                        "Обновить просмотр Git"
                    } else {
                        "Refresh Git preview"
                    },
                ));
            }
            Stage::Created(id) | Stage::Submitted(id, _, _, _) => {
                if !flow.reconnect {
                    body = body.child(Label::new(id.0.to_string()));
                }
                if flow.reconnect {
                    actions.push((
                        Action::Reauthorize,
                        if ru {
                            "Запросить доступ и проверить квитанцию"
                        } else {
                            "Request access and check receipt"
                        },
                    ));
                } else {
                    actions.push((Action::Lookup, UiLanguage::label(cx, "Check receipt")));
                }
            }
            Stage::Refresh(plan) => {
                body = body.child(Label::new(format!("#{} · {}", plan.task_id, plan.branch)));
                actions.push((
                    Action::Refresh,
                    if ru {
                        "Обновить просмотр Git"
                    } else {
                        "Refresh Git preview"
                    },
                ));
            }
            Stage::Review(review) => {
                let plan = review.plan();
                if plan.allowed_actions == ["git.prepare"] {
                    actions.push((
                        Action::Prepare,
                        if ru {
                            "Подтвердить подготовку Git"
                        } else {
                            "Confirm Git preparation"
                        },
                    ));
                } else {
                    actions.push((
                        Action::Refresh,
                        if ru {
                            "Обновить просмотр Git"
                        } else {
                            "Refresh Git preview"
                        },
                    ));
                }
                body = body
                    .child(
                        Label::new(if plan.may_switch_shared_branch {
                            if ru {
                                "Изменит ветку, индекс и файлы общей копии"
                            } else {
                                "Changes branch, index and shared files"
                            }
                        } else if ru {
                            "Изменения основной копии не переносятся"
                        } else {
                            "Local changes are excluded"
                        })
                        .color(Color::Warning),
                    )
                    .child(Label::new(format!(
                        "{} · {}\n{} → {}\nHEAD {}\n{} / {}\n{} → {}\n{}\n{} · {} · {}\n{} · {} · {}",
                        plan.repository_id,
                        plan.actual_root,
                        plan.current_branch,
                        plan.branch,
                        plan.head,
                        plan.base.remote,
                        plan.base.branch,
                        plan.base.local_sha.as_deref().unwrap_or("—"),
                        plan.base.cached_sha,
                        plan.execution_dir,
                        if ru {"Изменения"}else{"Changes"}, plan.changes.total,plan.changes.sample.join(", "),
                        if ru {"Файлы"}else{"Files"},plan.tree.total,plan.tree.sample.join(", ")
                    )));
            }
            Stage::Preparing(_, request) => {
                if !flow.reconnect {
                    body = body.child(Label::new(request.operation_id.0.to_string()));
                }
                if flow.reconnect {
                    actions.push((
                        Action::Reauthorize,
                        if ru {
                            "Запросить доступ и проверить подготовку"
                        } else {
                            "Request access and check preparation"
                        },
                    ));
                } else {
                    actions.push((Action::Status, UiLanguage::label(cx, "Check receipt")));
                }
            }
            Stage::Ready(ready) => {
                body = body.child(Label::new(format!("#{} · {}", ready.task_id, flow.title)));
                if flow.stand.as_ref().is_some_and(Stand::supports_profiles) {
                    body = body.child(
                        route.button(
                            Control::Git(Action::Profile(None)),
                            Button::new(
                                "default-rules",
                                if ru {
                                    "Правила проекта"
                                } else {
                                    "Project rules"
                                },
                            )
                            .toggle_state(flow.profile.is_none()),
                            window,
                            cx,
                        ),
                    );
                    if let Some(profiles) = &self.source.read(cx).settings.rule_profiles {
                        for (index, (name, text)) in profiles.iter().enumerate() {
                            let profile = context::RuleProfile {
                                name: name.clone(),
                                text: text.clone(),
                            };
                            if profile.prefix().is_ok() && safe_text(text) && safe_text(name) {
                                body = body.child(
                                    route.button(
                                        Control::Git(Action::Profile(Some(index))),
                                        Button::new(("rule-profile", index), format!("+ {name}"))
                                            .toggle_state(
                                                flow.profile
                                                    .as_ref()
                                                    .is_some_and(|selected| selected.name == *name),
                                            ),
                                        window,
                                        cx,
                                    ),
                                );
                            }
                        }
                    }
                    if let Some(profile) = &flow.profile {
                        body = body.child(div().child(profile.text.clone()));
                    }
                }
                if let Some(target) = &ready.git {
                    body = body.child(Label::new(format!(
                        "{} · {}\n{}\n{}",
                        if ru {
                            "Копия готова"
                        } else {
                            "Checkout ready"
                        },
                        target.actual_root,
                        target.branch,
                        target.sha
                    )));
                } else if let Some(stand) = &flow.stand {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        if ru {
                            "Без подготовки Git"
                        } else {
                            "Workspace"
                        },
                        stand.root()
                    )));
                }
                if flow.error.as_deref() == Some("Context changed") {
                    actions.push((
                        Action::ReplaceSelection,
                        if ru {
                            "Заменить текущим выделением"
                        } else {
                            "Replace with current selection"
                        },
                    ));
                }
                if flow.allows_check()
                    && self.source.read(cx).project.read(cx).is_local()
                    && let Some(stand) = flow.stand.as_ref().filter(|stand| stand.working())
                {
                    let source = self.source.read(cx);
                    let project = source.project.read(cx);
                    let root = Path::new(stand.root());
                    body = body.child(Label::new(if ru {
                        "Локальная проверка в исходной папке. Выберите доверенный тест Python или sh."
                    } else {
                        "Local check in the source folder. Choose a trusted Python or sh test."
                    }));
                    for (index, path) in crate::context::available_checks(project, root, cx)
                        .into_iter()
                        .enumerate()
                    {
                        let title = if ru {
                            "Проверить и добавить вывод"
                        } else {
                            "Run and add output"
                        };
                        if agent_hub::review::transfer::trusted_runner(Path::new(
                            path.path.as_unix_str(),
                        ))
                        .is_none()
                        {
                            body = body.child(
                                div()
                                    .text_sm()
                                    .child(UiLanguage::label(cx, "No trusted system runner")),
                            );
                            continue;
                        }
                        body = body.child(
                            route.button(
                                Control::RunCheck(path.clone()),
                                Button::new(
                                    ("run-check", index),
                                    format!(
                                        "{title} · {} {}",
                                        crate::context::check_command(path.path.as_unix_str()).0,
                                        path.path.as_unix_str()
                                    ),
                                )
                                .disabled(self.busy),
                                window,
                                cx,
                            ),
                        );
                    }
                }
                let extras = self.contexts.input(&ready.task_id, cx);
                let primary = self
                    .contexts
                    .choice
                    .as_ref()
                    .filter(|_| !self.contexts.omit_primary)
                    .map(|choice| {
                        self.contexts
                            .primary
                            .as_ref()
                            .map(|field| field.fragment(0, cx))
                            .unwrap_or_else(|| choice.fragment.clone())
                    });
                let size =
                    extras.size() + primary.as_ref().map_or(0, |item| item.source.text.len());
                let mut complete = extras.clone();
                if let Some(fragment) = primary.clone() {
                    complete.fragments.insert(0, fragment);
                }
                let total = execution_text(
                    &flow.rules,
                    flow.profile.as_ref(),
                    &flow.prompt,
                    &complete,
                    flow.stand.as_ref().is_some_and(Stand::working),
                )
                .ok()
                .map(|text| text.len())
                .map_or_else(|| "—".to_string(), |bytes| bytes.to_string());
                let sizes = if ru {
                    format!("Фрагменты {size} · всего {total}/16384 B")
                } else {
                    format!("Sources {size} · total {total}/16384 B")
                };
                let details = if ready.git.is_none() {
                    if ru {
                        "Права · tasks.read, tasks.write"
                    } else {
                        "Access · tasks.read, tasks.write"
                    }
                } else if flow.stand.as_ref().is_some_and(Stand::working) {
                    if ru {
                        "Права · tasks.read, tasks.write, git.prepare"
                    } else {
                        "Access · tasks.read, tasks.write, git.prepare"
                    }
                } else if ru {
                    "Модель · scripted · права · tasks.read, tasks.write, git.prepare"
                } else {
                    "Model · scripted · access · tasks.read, tasks.write, git.prepare"
                };
                body = body.child(div().text_sm().child(format!(
                    "{details} · {sizes} UTF-8\n{}",
                    super::creation_rules_label(flow.rules.rules_revision.0, &flow.rules.text, ru)
                )));
                let mut control = |id: &'static str, text: &'static str, action: Action| {
                    route.button(Control::Git(action), Button::new(id, text), window, cx)
                };
                body = body.child(
                    h_flex()
                        .child(control(
                            "git-edit",
                            match (self.contexts.edit_git, ru) {
                                (true, true) => "Готово",
                                (true, false) => "Done",
                                (false, true) => "Изменить",
                                (false, false) => "Edit",
                            },
                            Action::EditSources,
                        ))
                        .when(self.contexts.choice.is_some(), |row| {
                            row.child(control(
                                "git-toggle",
                                match (self.contexts.omit_primary, ru) {
                                    (true, true) => "Вернуть выделение",
                                    (true, false) => "Restore selection",
                                    (false, true) => "Исключить выделение",
                                    (false, false) => "Exclude selection",
                                },
                                Action::ToggleSelection,
                            ))
                        }),
                );
                if let Some(fragment) = primary {
                    let status = if fragment.source.unsaved {
                        "Unsaved buffer"
                    } else {
                        "Saved buffer"
                    };
                    body = body.child(div().text_sm().child(format!(
                        "{} · {} · {} B",
                        fragment.location(),
                        UiLanguage::label(cx, status),
                        fragment.source.text.len()
                    )));
                    if self.contexts.edit_git
                        && let Some(field) = &self.contexts.primary
                    {
                        body = body.child(h_flex().child(route.editor(
                            Control::Context(super::context_preview::ButtonAction::Field(
                                usize::MAX,
                                true,
                            )),
                            &field.output,
                            window,
                            cx,
                        )));
                    } else {
                        body = body.child(div().text_sm().child(fragment.source.text));
                    }
                }
                for fragment in extras.fragments {
                    if self.contexts.edit_git
                        && let Some(field) = self
                            .contexts
                            .entries
                            .get(&ready.task_id)
                            .and_then(|entries| entries.get(fragment.index))
                    {
                        body = body.child(h_flex().child(route.editor(
                            Control::Context(super::context_preview::ButtonAction::Field(
                                fragment.index,
                                true,
                            )),
                            &field.output,
                            window,
                            cx,
                        )));
                    }
                    if let context::Origin::Command {
                        command,
                        stack,
                        truncated,
                        ..
                    } = &fragment.source.origin
                    {
                        body = body.child(div().text_sm().child(command.clone()));
                        if *truncated {
                            body = body.child(
                                Label::new(if ru {
                                    "Вывод сокращён"
                                } else {
                                    "Output truncated"
                                })
                                .color(Color::Warning),
                            );
                        }
                        for (number, frame) in stack.iter().flatten().enumerate() {
                            body = body.child(route.button(
                                Control::Git(Action::RemoveFrame(fragment.index, number)),
                                Button::new(
                                    ("git-frame", fragment.index * 8 + number),
                                    format!("{} · {frame}", UiLanguage::label(cx, "Exclude")),
                                ),
                                window,
                                cx,
                            ));
                        }
                    }
                    body = body
                        .child(div().text_sm().child(format!(
                            "{} · {}\n{}",
                            UiLanguage::label(cx, fragment.kind()),
                            fragment.location(),
                            fragment.source.text
                        )))
                        .child(route.button(
                            Control::Git(Action::Exclude(fragment.index)),
                            Button::new(
                                ("git-exclude", fragment.index),
                                UiLanguage::label(cx, "Exclude"),
                            ),
                            window,
                            cx,
                        ));
                }
                if ready
                    .git
                    .as_ref()
                    .is_some_and(|target| target.mode == "isolated")
                    && !flow.stand.as_ref().is_some_and(Stand::source_protected)
                {
                    body = body.child(
                        div()
                            .text_sm()
                            .child(UiLanguage::label(cx, NO_SOURCE_PROTECTION)),
                    );
                } else if let Some(reason) = flow
                    .stand
                    .as_ref()
                    .and_then(|stand| stand.launch_restriction(&flow.rules))
                {
                    body = body.child(div().text_sm().child(UiLanguage::label(cx, reason)));
                } else {
                    actions.push((
                        Action::Preview(false),
                        UiLanguage::label(cx, "Send for launch preview"),
                    ));
                    if flow.stand.as_ref().is_some_and(Stand::can_enqueue) {
                        actions.push((
                            Action::Preview(true),
                            UiLanguage::label(cx, "Send for queue preview"),
                        ));
                    }
                }
            }
            Stage::Preview(query, plan, queue, ..) => {
                let target = &plan.context.target;
                let operation = match (*queue, ru) {
                    (true, true) => "Очередь",
                    (true, false) => "Queue",
                    (false, true) => "Запуск",
                    (false, false) => "Launch",
                };
                let details = access_description(
                    &plan.context.access,
                    plan.plan.model.as_deref(),
                    &target.target.base,
                    &target.target.mode,
                    ru,
                );
                let rules = super::creation_rules_label(
                    plan.context.rules.rules_revision.0,
                    &plan.context.rules.text,
                    ru,
                );
                body = body.child(div().text_sm().child(format!(
                    "{operation} · {} B UTF-8\n{details}\n{rules}",
                    plan.context.prompt_bytes
                )));
                if flow.stand.as_ref().is_some_and(Stand::working) {
                    let checks = UiLanguage::label(cx, "Checks");
                    let commands = plan
                        .context
                        .verification
                        .get("checks")
                        .and_then(|items| items.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !commands.is_empty() {
                        body = body.child(div().text_sm().child(UiLanguage::label(
                            cx,
                            "One check command only. No automatic fixes or review.",
                        )));
                    }
                    body = body.child(div().text_sm().child(format!(
                        "{} · {checks} · {}",
                        plan.plan.agent,
                        if commands.is_empty() {
                            "—"
                        } else {
                            &commands
                        }
                    )));
                }
                for (source, info) in query.sources.iter().zip(&plan.context.sources) {
                    let fragment = crate::context::Fragment {
                        local: None,
                        selection: None,
                        index: info.index,
                        disk: None,
                        source: source.clone(),
                    };
                    let status = if source.unsaved {
                        UiLanguage::label(cx, "Unsaved buffer")
                    } else {
                        ""
                    };
                    body = body.child(div().text_sm().child(format!(
                        "{} · {} · {} · {} B {status}",
                        UiLanguage::label(cx, fragment.kind()),
                        fragment.location(),
                        UiLanguage::label(
                            cx,
                            match info.disk.as_str() {
                                "matches" => "Matches disk",
                                "differs" => "Differs from disk",
                                _ => "Disk comparison unavailable",
                            }
                        ),
                        source.text.len()
                    )));
                }
                let path = target_description(
                    &target.actual_root,
                    target.branch.as_deref(),
                    target.sha.as_deref(),
                );
                body = body
                    .child(Label::new(path))
                    .child(Label::new(UiLanguage::label(cx, EXACT_PROMPT)).color(Color::Accent))
                    .child(Label::new(plan.plan.prompt.clone()));
                actions.push((
                    Action::Confirm(*queue),
                    match (*queue, ru) {
                        (true, true) => "Поставить в очередь",
                        (true, false) => "Enqueue",
                        (false, true) => "Подтвердить запуск",
                        (false, false) => "Confirm launch",
                    },
                ));
                actions.push((
                    Action::EditSources,
                    if ru {
                        "Изменить фрагменты"
                    } else {
                        "Edit fragments"
                    },
                ));
            }
            Stage::Done(receipt, queue) => {
                body = body.child(Label::new(match (*queue, ru) {
                    (true, true) => "Постановка подтверждена",
                    (true, false) => "Enqueue confirmed",
                    (false, true) => "Запуск подтверждён",
                    (false, false) => "Launch confirmed",
                }));
                body = body.child(Label::new(format!(
                    "#{} · {}",
                    receipt.task.task_id, receipt.operation_id.0
                )));
            }
        }
        actions.push((Action::Exit, UiLanguage::label(cx, "Back to tasks")));
        for (action, name) in actions {
            body =
                body.child(route.button(Control::Git(action), Button::new(name, name), window, cx));
        }
        body
    }
}

#[cfg(test)]
#[test]
fn preview_failure_does_not_suggest_receipt_lookup() {
    for (russian, receipt) in [(true, "сверки"), (false, "receipt")] {
        assert!(!reconnect_message(false, russian).contains(receipt));
        assert!(reconnect_message(true, russian).contains(receipt));
    }
}

#[cfg(test)]
#[test]
fn pending_start_blocks_second_operation_until_manual_resolution() -> Result<()> {
    let records = RemoteStarts::default();
    let first = RemoteStart {
        profile: "/host/profile".into(),
        root: "/work/project".into(),
        operation: OperationId(Uuid::new_v4()),
        task: "A".into(),
        revision: Counter(1),
        queue: false,
        git_access: true,
    };
    let second = RemoteStart {
        task: "B".into(),
        operation: OperationId(Uuid::new_v4()),
        queue: true,
        ..first.clone()
    };
    records.insert(first.clone())?;
    assert!(records.insert(second.clone()).is_err());
    records.remove(&second.operation)?;
    assert!(records.find(Path::new("/other"), &first.root).is_none());
    assert_eq!(
        records
            .find(&first.profile, &first.root)
            .map(|item| item.operation),
        Some(first.operation.clone())
    );
    records.remove(&first.operation)?;
    records.insert(second)?;
    assert_eq!(
        records
            .find(&first.profile, &first.root)
            .map(|item| item.task)
            .as_deref(),
        Some("B")
    );
    Ok(())
}

#[test]
fn supplement_counts_towards_exact_prompt_limit() -> Result<()> {
    let rules = context::Rules {
        project_id: ProjectId("p".into()),
        rules_revision: Counter(1),
        enabled: false,
        text: String::new(),
        git: None,
        workflow: None,
        isolate_new_tasks: false,
    };
    let profile = context::RuleProfile {
        name: "Тесты".into(),
        text: "проверка".into(),
    };
    let prefix = profile
        .prefix()
        .map_err(|_| anyhow::anyhow!("Invalid fixture"))?;
    let prompt = "a".repeat(crate::context::LIMIT - prefix.len());
    let render =
        |text: &str| execution_text(&rules, Some(&profile), text, &ContextDraft::default(), true);
    assert_eq!(render(&prompt)?.len(), crate::context::LIMIT);
    assert_eq!(render(&(prompt + "x"))?.len(), crate::context::LIMIT + 1);
    Ok(())
}

fn selected_mode(mode: Option<&str>, ru: bool) -> &str {
    mode.filter(|value| !value.trim().is_empty())
        .unwrap_or(if ru {
            "режим из настроек"
        } else {
            "Configured mode"
        })
}

#[test]
fn selection_preserves_explicit_mode() {
    for ru in [true, false] {
        assert_eq!(selected_mode(Some("read-only"), ru), "read-only");
        for mode in [None, Some(" ")] {
            assert_eq!(
                selected_mode(mode, ru),
                if ru {
                    "режим из настроек"
                } else {
                    "Configured mode"
                }
            );
        }
    }
}
