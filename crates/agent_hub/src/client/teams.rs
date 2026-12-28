use super::ssh::Location as Directory;
use super::{
    connection::{Connection, Endpoint},
    git_preview,
    review::grant,
};
use anyhow::{Context, Result, ensure};
pub use hub_protocol::{Card, Decision, Pending, g07 as wire};
use hub_protocol::{GetTask, ProjectId, Welcome};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use wire::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Teams,
    Repositories,
    Both,
}
impl Scope {
    pub fn discover(endpoint: &Endpoint) -> Result<Vec<Self>> {
        let connection = match endpoint.office(None) {
            Ok(connection) => connection,
            Err(error) if error.is::<super::connection::Incompatible>() => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok([Self::Teams, Self::Repositories, Self::Both]
            .into_iter()
            .filter(|scope| scope.supported(connection.welcome()))
            .collect())
    }
    fn actions(self) -> Vec<String> {
        let mut actions = vec!["tasks.read", "tasks.write"];
        if self != Self::Repositories {
            actions.push("interactions");
        }
        actions.push("git.prepare");
        if self != Self::Repositories {
            actions.push("teams");
        }
        if self != Self::Teams {
            actions.push("repositories");
        }
        actions.into_iter().map(String::from).collect()
    }
    pub(super) fn supported(self, welcome: &Welcome) -> bool {
        matches!(welcome.version.as_str(), "1.8" | "1.9")
            && self
                .actions()
                .iter()
                .all(|action| welcome.capabilities.contains(action))
    }
}
#[derive(Clone, Default)]
pub struct Receipts(Arc<std::sync::Mutex<Vec<Outstanding>>>);
#[derive(Clone)]
struct Outstanding {
    endpoint: Endpoint,
    directory: Directory,
    scope: Scope,
    command: Command,
}
impl Receipts {
    fn find(&self, endpoint: &Endpoint, root: &Path) -> Result<Option<Outstanding>> {
        let entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt store unavailable"))?;
        Ok(entries
            .iter()
            .find(|entry| entry.endpoint.same_profile(endpoint) && entry.directory.matches(root))
            .cloned())
    }
    pub fn operation(&self, endpoint: &Endpoint, root: &Path) -> Result<Option<Uuid>> {
        Ok(self
            .find(endpoint, root)?
            .map(|entry| entry.command.operation().0))
    }
    pub fn restore(
        &self,
        endpoint: Endpoint,
        root: &Path,
        valid: Arc<AtomicBool>,
        operation: Uuid,
    ) -> Result<Session> {
        let entry = self
            .find(&endpoint, root)?
            .context("No matching operation")?;
        ensure!(
            operation == entry.command.operation().0,
            "Operation changed"
        );
        if !endpoint.is_remote() {
            entry.endpoint.validate()?;
        }
        let mut session = Session::open(endpoint, root, valid, entry.scope, self.clone())?;
        ensure!(
            session.directory.same_directory(&entry.directory) && entry.directory.matches(root),
            "Project changed"
        );
        session.pending = Some(entry.command);
        Ok(session)
    }
}
#[derive(Debug)]
struct ChangedSnapshot;

impl std::error::Error for ChangedSnapshot {}
impl std::fmt::Display for ChangedSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Inconsistent team snapshot")
    }
}

#[derive(Debug)]
pub struct WrongProject;
impl std::fmt::Display for WrongProject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Wrong project")
    }
}
impl std::error::Error for WrongProject {}

fn failure(error: hub_client::Error) -> anyhow::Error {
    let wrong = matches!(&error, hub_client::Error::Protocol(Kind::WrongProject))
        || matches!(&error,hub_client::Error::Remote(remote) if remote.data.kind==Kind::WrongProject);
    let error = git_preview::failure(error);
    if wrong {
        error.context(WrongProject)
    } else {
        error
    }
}

#[test]
fn wrong_project_preserves_access_reset() {
    let error = read_failure(hub_client::Error::Protocol(Kind::WrongProject));
    assert!(error.is::<WrongProject>());
    assert!(git_preview::needs_access(&error));
    assert!(!read_failure(hub_client::Error::Protocol(Kind::AccessDenied)).is::<WrongProject>());
}

fn read_failure(error: hub_client::Error) -> anyhow::Error {
    let changed = match &error {
        hub_client::Error::Protocol(kind) => matches!(
            kind,
            Kind::Unavailable
                | Kind::StaleRevision
                | Kind::StaleRules
                | Kind::StaleResult
                | Kind::StaleRun
        ),
        hub_client::Error::Remote(remote) => matches!(
            remote.data.kind,
            Kind::StaleRevision | Kind::StaleRules | Kind::StaleResult | Kind::StaleRun
        ),
        _ => false,
    };
    if changed {
        failure(error).context(ChangedSnapshot)
    } else {
        failure(error)
    }
}

#[derive(Clone, Copy)]
struct Sample {
    owner: u64,
    high_water: u64,
    at: std::time::Instant,
}
impl Sample {
    fn observe(previous: Option<Self>, owner: u64, at: std::time::Instant) -> Option<Self> {
        if owner == 0 {
            return None;
        }
        let high_water = match previous {
            Some(previous) => owner.max(previous.now(at)?),
            None => owner,
        };
        Some(Self {
            owner,
            high_water,
            at,
        })
    }
    fn now(self, at: std::time::Instant) -> Option<u64> {
        self.high_water.checked_add(
            at.checked_duration_since(self.at)?
                .as_millis()
                .try_into()
                .ok()?,
        )
    }
    fn age(self, timestamp: u64, at: std::time::Instant) -> Option<u64> {
        if timestamp == 0 || timestamp > self.owner {
            return None;
        }
        self.now(at)?
            .checked_sub(timestamp)
            .filter(|age| *age < 15_000)
    }
}

#[test]
fn indicator_age_tracks_owner_and_never_renews_a_repeated_sample() -> Result<()> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    for owner in [40_000, 1_900_000_000_000] {
        let sample = Sample::observe(None, owner, start).context("No sample")?;
        assert_eq!(sample.age(owner - 1000, start), Some(1000));
        assert_eq!(sample.age(owner + 1, start), None);
        assert_eq!(sample.age(owner - 15_000, start), None);
        let later = start + Duration::from_secs(14);
        let repeated = Sample::observe(Some(sample), owner, later).context("No repeated sample")?;
        assert_eq!(repeated.age(owner - 1000, later), None);
        assert_eq!(repeated.age(owner, later), Some(14_000));
        assert_eq!(repeated.age(owner, later + Duration::from_secs(1)), None);
    }
    Ok(())
}

pub struct Session {
    sample: Option<Sample>,
    receipts: Receipts,
    proposal: Option<(Draft, Preview, Vec<crate::review::transfer::RegisteredCopy>)>,
    pending: Option<Command>,
    endpoint: Endpoint,
    connection: Connection,
    project_id: ProjectId,
    root: PathBuf,
    directory: Directory,
    valid: Arc<AtomicBool>,
    scope: Scope,
}
#[derive(Clone)]
pub struct State {
    sample: Option<Sample>,
    selected: Option<String>,
    pub cards: Vec<Card>,
    pub requests: Vec<Pending>,
    pub office: Option<Office>,
    pub plan: Option<Plan>,
    pub catalog: Option<Catalog>,
    pub attached: Option<Catalog>,
}
pub fn specialists<'a>(office: &'a Office, owner: &'a str) -> impl Iterator<Item = &'a Team> {
    office.teams.iter().filter(move |team| {
        team.available && team.group != owner && !team.specialty.trim().is_empty()
    })
}

#[test]
fn parallel_routes_exclude_owner_and_blank_specialties() {
    let mut office = Office {
        project_id: ProjectId("p".into()),
        enabled: true,
        allowed_actions: vec![],
        teams: ["north", "south", "lobby"]
            .into_iter()
            .map(|name| Team {
                group: name.into(),
                name: name.into(),
                specialty: "test".into(),
                available: true,
                reason: None,
                roles: vec![],
            })
            .collect(),
    };
    assert_eq!(
        specialists(&office, "north")
            .map(|team| team.group.as_str())
            .collect::<Vec<_>>(),
        ["south", "lobby"]
    );
    assert_eq!(
        specialists(&office, "south")
            .map(|team| team.group.as_str())
            .collect::<Vec<_>>(),
        ["north", "lobby"]
    );
    if let Some(team) = office.teams.last_mut() {
        team.specialty = " ".into();
    }
    assert_eq!(specialists(&office, "north").count(), 1);
}

pub fn writable_pair(catalog: &Catalog) -> Option<[&Repository; 2]> {
    if catalog.mode.as_deref() != Some("manual") || catalog.repositories.len() != 2 {
        return None;
    }
    let mut writable = catalog.repositories.iter().filter(|repo| !repo.read_only);
    let first = writable.next()?;
    let second = writable.find(|repo| {
        repo.repository_id != first.repository_id
            && !Path::new(&repo.root).starts_with(&first.root)
            && !Path::new(&first.root).starts_with(&repo.root)
            && (repo.worktree.is_none() || repo.worktree != first.worktree)
    })?;
    Some([first, second])
}

#[test]
fn automatic_routes_skip_read_only_and_duplicate_targets() -> Result<()> {
    let mut catalog: Catalog = serde_json::from_value(
        serde_json::json!({"project_id":"A","task_id":"1","revision":"1","rules_revision":"1","mode":"agent","allowed_actions":[],"repositories":[{"repository_id":"one","root":"/work/a","worktree":null,"branch":null,"base_sha":null,"read_only":false,"complete":true,"checks":[],"changes":[]}]}),
    )?;
    let mut other = catalog.repositories.first().context("missing")?.clone();
    other.repository_id = "two".into();
    catalog.repositories.push(other.clone());
    assert!(writable_pair(&catalog).is_none());
    catalog.repositories.pop();
    other.root = "/work/b".into();
    other.read_only = true;
    catalog.repositories.push(other.clone());
    assert!(writable_pair(&catalog).is_none());
    catalog.repositories.pop();
    other.read_only = false;
    catalog.repositories.push(other);
    assert!(writable_pair(&catalog).is_none());
    catalog.mode = Some("manual".into());
    let [first, second] = writable_pair(&catalog).context("missing pair")?;
    assert_eq!(
        (&*first.repository_id, &*second.repository_id),
        ("one", "two")
    );
    Ok(())
}

impl State {
    pub fn observation_age(&self, timestamp: u64) -> Option<u64> {
        self.sample?.age(timestamp, std::time::Instant::now())
    }

    pub fn ssh_copy_confirmed(&self, parent: &Path, task: &str, repo: &Repository) -> bool {
        let (Some(all), Some(attached), Some(copy)) =
            (&self.catalog, &self.attached, &repo.worktree)
        else {
            return false;
        };
        let root = Path::new(&repo.root);
        self.selected.as_deref() == Some(task)
            && attached.task_id.as_deref() == Some(task)
            && all.project_id == attached.project_id
            && all.task_id.is_none()
            && !repo.repository_id.is_empty()
            && root.starts_with(parent)
            && super::ssh::checked_path(root).is_ok()
            && copy != &repo.root
            && super::ssh::checked_path(Path::new(copy)).is_ok()
            && all
                .repositories
                .iter()
                .any(|entry| entry.repository_id == repo.repository_id && entry.root == repo.root)
            && attached.repositories.iter().any(|entry| {
                entry.repository_id == repo.repository_id
                    && entry.root == repo.root
                    && entry.worktree == repo.worktree
            })
            && [all, attached].iter().all(|catalog| {
                catalog
                    .repositories
                    .iter()
                    .filter(|entry| {
                        entry.repository_id == repo.repository_id || entry.root == repo.root
                    })
                    .count()
                    == 1
            })
    }
}

pub fn allows(actions: &[String], action: &str) -> bool {
    actions.iter().any(|name| name == action)
}
impl Session {
    pub fn open(
        endpoint: Endpoint,
        root: &Path,
        valid: Arc<AtomicBool>,
        scope: Scope,
        receipts: Receipts,
    ) -> Result<Self> {
        let directory = endpoint.guard(root)?;
        ensure!(valid.load(Ordering::Acquire), "Access revoked");
        let mut connection = endpoint.office(Some(scope))?;
        let (project, _binding) =
            grant(&mut connection, root, &directory, &valid, scope.actions())?;
        let mut session = Self {
            sample: None,
            receipts,
            proposal: None,
            pending: None,
            endpoint,
            connection,
            project_id: project.project_id,
            root: root.to_owned(),
            directory,
            valid,
            scope,
        };
        session.refresh()?;
        Ok(session)
    }
    fn check(&self) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.valid.load(Ordering::Acquire) && self.directory.matches(&self.root),
            "Project changed"
        );
        Ok(())
    }
    fn refresh(&mut self) -> Result<()> {
        self.check()?;
        self.connection
            .client
            .subscribe(self.project_id.clone())
            .map_err(read_failure)
    }
    pub fn read(&mut self, task: Option<&str>) -> Result<State> {
        for delay in [40, 120, 320] {
            match self.read_snapshot(task) {
                Err(error) if error.is::<ChangedSnapshot>() => {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                }
                result => return result,
            }
        }
        self.read_snapshot(task)
    }
    fn read_snapshot(&mut self, task: Option<&str>) -> Result<State> {
        self.refresh()?;
        let project_id = self.project_id.clone();
        let effective = self
            .connection
            .welcome()
            .capabilities
            .iter()
            .any(|name| name == "context.effective");
        let client = &mut self.connection.client;
        let mut state = State {
            sample: None,
            selected: task.map(str::to_owned),
            cards: Vec::new(),
            requests: Vec::new(),
            office: None,
            plan: None,
            catalog: None,
            attached: None,
        };
        if self.scope != Scope::Repositories {
            let mut office = client
                .call(Teams {
                    project_id: project_id.clone(),
                })
                .map_err(read_failure)?;
            if !effective {
                for role in office.teams.iter_mut().flat_map(|team| &mut team.roles) {
                    role.effective = None;
                }
            }
            state.office = Some(office);
        }
        if self.scope != Scope::Teams {
            state.catalog = Some(
                client
                    .call(Repositories {
                        project_id: project_id.clone(),
                        task_id: None,
                    })
                    .map_err(read_failure)?,
            );
        }
        if let Some(task_id) = task {
            let reply = client
                .call(GetTask {
                    project_id: project_id.clone(),
                    task_id: task_id.into(),
                })
                .map_err(read_failure)?;
            let view = client.view().context("Missing subscription")?;
            let mut matching = view.tasks.iter().filter(|row| row.task_id == task_id);
            let row = matching.next().context("Missing task")?;
            ensure!(
                matching.next().is_none()
                    && !reply.task.archived
                    && reply.task.task_id == task_id
                    && reply.task.revision.0 == row.revision.0,
                ChangedSnapshot
            );
            let permitted = |name| {
                allows(&row.allowed_actions, name) && allows(&reply.task.allowed_actions, name)
            };
            let plan = state.office.is_some() && permitted("teams.plan");
            let repositories = state.catalog.is_some() && permitted("repositories.list");
            let stop = permitted("tasks.stop");
            if plan {
                let mut result = client
                    .call(PlanQuery {
                        project_id: project_id.clone(),
                        task_id: task_id.into(),
                    })
                    .map_err(read_failure)?;
                ensure!(result.revision.0 == reply.task.revision.0, ChangedSnapshot);
                if effective {
                    check_roles(
                        &state.office.as_ref().context("Missing office")?.teams,
                        &result.teams,
                    )?;
                } else {
                    result.teams.clear();
                }
                restrict_team_actions(&mut result, stop);
                state.plan = Some(result);
            }
            if repositories {
                let started = std::time::Instant::now();
                state.attached = Some(
                    client
                        .call(Repositories {
                            project_id,
                            task_id: Some(task_id.into()),
                        })
                        .map_err(read_failure)?,
                );
                let owner = state
                    .attached
                    .as_ref()
                    .and_then(|catalog| catalog.observed_at_ms)
                    .map(|counter| counter.0)
                    .or_else(|| {
                        if self.endpoint.is_remote() {
                            return None;
                        }
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()?
                            .as_millis()
                            .try_into()
                            .ok()
                    });
                if let Some(sample) =
                    owner.and_then(|owner| Sample::observe(self.sample, owner, started))
                {
                    self.sample = Some(sample);
                    state.sample = Some(sample);
                }
            }
            let view = client.view().context("Missing subscription")?;
            ensure!(view.tasks.iter().any(|card|card.task_id==task_id && card.revision.0==reply.task.revision.0),ChangedSnapshot);
            if let Some(attached) = &state.attached {
                ensure!(
                    attached.task_id.as_deref() == Some(task_id)
                        && attached
                            .revision
                            .is_some_and(|revision| revision.0 == reply.task.revision.0),
                    ChangedSnapshot
                );
            }
            if let Some(plan) = &state.plan {
                let active = view.active.iter().find(|run| run.task_id == task_id);
                ensure!(
                    active.map(|run| &run.run_token) == plan.run_token.as_ref(),
                    ChangedSnapshot
                );
            }
            if let Some(token) = state.plan.as_ref().and_then(|plan| plan.run_token.as_ref()) {
                state.requests = view
                    .pending
                    .iter()
                    .filter(|item| {
                        item.task_id == task_id
                            && item.run_token == *token
                            && item.revision.is_some()
                            && item.details_error.is_none()
                            && super::agent_hub::tasks::unexpired(item)
                    })
                    .cloned()
                    .collect();
            }
        }
        state.cards = client
            .view()
            .context("Missing subscription")?
            .tasks
            .iter()
            .filter(|card| !card.archived)
            .cloned()
            .collect();
        self.check()?;
        Ok(state)
    }
    pub fn open_office(&mut self) -> Result<()> {
        let state = self.read(None)?;
        ensure!(
            state.office.is_some_and(
                |office| office.enabled && allows(&office.allowed_actions, "desktop.open")
            ),
            "Office unavailable"
        );
        self.connection
            .client
            .call(Open {
                project_id: self.project_id.clone(),
                target: "office".into(),
            })
            .map_err(failure)?;
        Ok(())
    }
}

use hub_protocol::{Kind, Method, OperationGet, OperationId, Receipt, Stop};
use uuid::Uuid;
#[derive(Clone)]
pub enum Draft {
    Team(TeamPreview),
    Selection(RepositoryPreview),
}
#[derive(Clone)]
enum Command {
    Start(Start),
    Resume(Resume),
    Handoff(Handoff),
    Selection(SetRepositories),
    Stop(Stop),
    Approve(hub_protocol::Approve),
    Answer(hub_protocol::Answer),
}
impl Command {
    fn record(&self) -> super::journal::Record {
        use super::journal::{Action, Record};
        let id = self.operation().0;
        match self {
            Self::Start(r) => Record::new(
                id,
                Action::TeamStart,
                &r.preview.task_id,
                r.preview.expected_revision.0,
            ),
            Self::Resume(r) => Record::new(
                id,
                Action::TeamResume,
                &r.preview.task_id,
                r.preview.expected_revision.0,
            ),
            Self::Handoff(r) => Record::new(
                id,
                Action::Handoff,
                &r.preview.task_id,
                r.preview.expected_revision.0,
            ),
            Self::Selection(r) => Record::new(
                id,
                Action::Repositories,
                &r.preview.task_id,
                r.preview.expected_revision.0,
            ),
            Self::Stop(r) => Record::new(id, Action::TeamStop, &r.task_id, r.expected_revision.0),
            Self::Approve(r) => Record::new(id, Action::Approve, &r.task_id, r.expected_revision.0)
                .run(&r.run_token.0),
            Self::Answer(r) => Record::new(id, Action::Answer, &r.task_id, r.expected_revision.0)
                .run(&r.run_token.0),
        }
    }
    fn operation(&self) -> OperationId {
        match self {
            Self::Start(command) => command.operation_id.clone(),
            Self::Resume(command) => command.operation_id.clone(),
            Self::Handoff(command) => command.operation_id.clone(),
            Self::Selection(command) => command.operation_id.clone(),
            Self::Stop(command) => command.operation_id.clone(),
            Self::Approve(command) => command.operation_id.clone(),
            Self::Answer(command) => command.operation_id.clone(),
        }
    }
    fn check(&self, project: &ProjectId, receipt: &Receipt) -> Result<()> {
        fn verify<T: Method<Output = Receipt>>(
            command: T,
            receipt: &Receipt,
            project: &ProjectId,
        ) -> Result<()> {
            ensure!(
                receipt.project_id == *project && command.check(receipt).is_ok(),
                "Receipt mismatch"
            );
            if let Some(active) = &receipt.active {
                ensure!(active.task_id == receipt.task.task_id, "Wrong active task");
            }
            Ok(())
        }
        match self.clone() {
            Self::Start(mut command) => {
                command.preview.project_id = project.clone();
                verify(command, receipt, project)
            }
            Self::Resume(mut command) => {
                command.preview.project_id = project.clone();
                verify(command, receipt, project)
            }
            Self::Handoff(mut command) => {
                command.preview.project_id = project.clone();
                verify(command, receipt, project)
            }
            Self::Selection(mut command) => {
                command.preview.project_id = project.clone();
                verify(command, receipt, project)
            }
            Self::Approve(mut command) => {
                command.project_id = project.clone();
                verify(command, receipt, project)
            }
            Self::Answer(mut command) => {
                command.project_id = project.clone();
                verify(command, receipt, project)
            }
            Self::Stop(mut command) => {
                command.project_id = project.clone();
                verify(command, receipt, project)
            }
        }
    }
}
fn same<T: serde::Serialize>(left: &T, right: &T) -> Result<bool> {
    Ok(serde_json::to_value(left)? == serde_json::to_value(right)?)
}
fn verify_copies(
    remote: bool,
    parent: &Path,
    preview: &Preview,
    previous: Option<&[crate::review::transfer::RegisteredCopy]>,
) -> Result<Vec<crate::review::transfer::RegisteredCopy>> {
    use crate::review::transfer::{RegisteredCopy, verify_checkout};
    let mut pins = Vec::new();
    for repo in &preview.repositories {
        let root = Path::new(&repo.root);
        if remote {
            super::ssh::checked_path(root)?;
            ensure!(root.starts_with(parent), "Wrong SSH repository");
            if let Some(copy) = &repo.worktree {
                super::ssh::checked_path(Path::new(copy))?;
                ensure!(
                    repo.branch.is_some() && repo.base_sha.is_some(),
                    "Incomplete SSH worktree"
                );
            }
            continue;
        }
        ensure!(
            root.starts_with(parent) && root.canonicalize()? == root,
            "Wrong repository"
        );
        if let Some(copy) = repo.worktree.as_deref().map(Path::new) {
            ensure!(
                previous.is_none_or(|old| old
                    .get(pins.len())
                    .is_some_and(|pin| pin.matches(root, copy))),
                "Worktree replaced"
            );
            let pin = RegisteredCopy::capture(root, copy)?;
            smol::block_on(verify_checkout(
                root,
                copy,
                repo.branch.as_deref().context("Missing branch")?,
                repo.base_sha.as_deref().context("Missing SHA")?,
            ))?;
            pins.push(pin);
        }
    }
    Ok(pins)
}
fn check_roles(listed: &[Team], planned: &[Team]) -> Result<()> {
    ensure!(listed.len() == planned.len(), ChangedSnapshot);
    for team in listed {
        let current = planned
            .iter()
            .find(|item| item.group == team.group)
            .ok_or(ChangedSnapshot)?;
        ensure!(current.roles.len() == team.roles.len(), ChangedSnapshot);
        for role in &team.roles {
            let other = current
                .roles
                .iter()
                .find(|item| item.role == role.role)
                .ok_or(ChangedSnapshot)?;
            ensure!(same(role, other)?, ChangedSnapshot);
        }
    }
    Ok(())
}

fn restrict_team_actions(plan: &mut Plan, stop: bool) {
    // Protection of a single isolated checkout does not cover a multi-role assignment.
    plan.allowed_actions
        .retain(|name| stop && name == "tasks.stop");
}

pub fn known_plan(plan: &Plan) -> bool {
    matches!(
        plan.stage.as_str(),
        "draft"
            | "planning"
            | "executing"
            | "checking"
            | "reviewing"
            | "awaiting_acceptance"
            | "completed"
            | "failed"
            | "recovering"
            | "interrupted"
    ) && plan
        .steps
        .iter()
        .all(|step| matches!(step.state.as_str(), "pending" | "running" | "completed"))
}
fn held_by_plan(plan: &Plan, group: &str) -> bool {
    plan.run_token.is_some()
        && (plan.group.as_deref() == Some(group)
            || plan
                .transfer
                .as_ref()
                .is_some_and(|transfer| transfer.target == group)
            || plan
                .steps
                .iter()
                .any(|progress| progress.state == "running" && progress.step.group == group))
}
pub fn handoff_candidate(plan: &Plan, team: &Team) -> bool {
    team.available || (team.reason.as_deref() == Some("busy") && held_by_plan(plan, &team.group))
}
fn team_matches(plan: &Plan, handoff: bool, listed: &Team, shown: &Team) -> Result<bool> {
    let mut expected = listed.clone();
    if handoff && !listed.available && shown.available && handoff_candidate(plan, listed) {
        expected.available = true;
        expected.reason = None;
    }
    same(&expected, shown)
}
impl Draft {
    fn task(&self) -> &str {
        match self {
            Self::Team(query) => &query.task_id,
            Self::Selection(query) => &query.task_id,
        }
    }
    fn matches_task(
        &self,
        selected: Option<&str>,
        plan: Option<&str>,
        attached: Option<&str>,
    ) -> bool {
        selected == Some(self.task())
            && plan.is_none_or(|id| id == self.task())
            && attached.is_none_or(|id| id == self.task())
    }
    fn validate(&self, state: &State, preview: Option<&Preview>) -> Result<()> {
        ensure!(
            self.matches_task(
                state.selected.as_deref(),
                state.plan.as_ref().map(|plan| plan.task_id.as_str()),
                state
                    .attached
                    .as_ref()
                    .and_then(|catalog| catalog.task_id.as_deref())
            ),
            "Task selection changed"
        );
        let card = state
            .cards
            .iter()
            .find(|row| row.task_id == self.task())
            .context("Task unavailable")?;
        match self {
            Self::Selection(query) => {
                let attached = state.attached.as_ref().context("No task repositories")?;
                let catalog = state.catalog.as_ref().context("No catalog")?;
                ensure!(
                    attached.task_id.as_deref() == Some(query.task_id.as_str())
                        && attached.project_id == query.project_id
                        && attached
                            .revision
                            .is_some_and(|revision| revision.0 == query.expected_revision.0)
                        && card.revision.0 == query.expected_revision.0
                        && attached.rules_revision.0 == query.rules_revision.0
                        && allows(&attached.allowed_actions, "tasks.set_repositories"),
                    "Selection changed"
                );
                ensure!(
                    matches!(query.mode.as_str(), "manual" | "agent") && !query.items.is_empty(),
                    "Choose repositories"
                );
                let mut ids = std::collections::BTreeSet::new();
                for item in &query.items {
                    let repo = catalog
                        .repositories
                        .iter()
                        .find(|repo| repo.repository_id == item.repository_id)
                        .context("Unknown repository")?;
                    ensure!(
                        ids.insert(&item.repository_id) && (!repo.read_only || item.read_only),
                        "Invalid repository selection"
                    );
                }
                if let Some(value) = preview {
                    ensure!(query.check(value).is_ok(), "Selection changed");
                }
            }
            Self::Team(query) => {
                let plan = state.plan.as_ref().context("No plan")?;
                let office = state.office.as_ref().context("No teams")?;
                ensure!(
                    office.enabled
                        && known_plan(plan)
                        && query.project_id == plan.project_id
                        && query.expected_revision.0 == plan.revision.0
                        && query.expected_revision.0 == card.revision.0
                        && query.rules_revision.0 == plan.rules_revision.0
                        && allows(&plan.allowed_actions, &query.action)
                        && (query.action != "teams.start"
                            || allows(&plan.dispatches, &query.dispatch))
                        && query.run_token == plan.run_token,
                    "Plan changed"
                );
                let available = |group: &str| {
                    office
                        .teams
                        .iter()
                        .any(|team| team.available && team.group == group)
                };
                ensure!(
                    query.action == "teams.handoff" || available(&query.group),
                    "Unavailable group"
                );
                match query.action.as_str() {
                    "teams.start" => {
                        ensure!(
                            query.run_token.is_none()
                                && query.step.is_none()
                                && query.transfer.is_none(),
                            "Invalid start"
                        );
                        if !query.steps.is_empty() {
                            let attached = state
                                .attached
                                .as_ref()
                                .context("Missing repository selection")?;
                            let [first, second] = query.steps.as_slice() else {
                                anyhow::bail!("Two steps required")
                            };
                            ensure!(
                                query.dispatch == "parallel"
                                    && writable_pair(attached).is_some()
                                    && first.group != second.group
                                    && first.repository_id != second.repository_id,
                                "Invalid parallel plan"
                            );
                            let selected = |step: &Step| {
                                attached.repositories.iter().find(|repo| {
                                    !repo.read_only
                                        && Some(&repo.repository_id) == step.repository_id.as_ref()
                                })
                            };
                            let left = selected(first).context("Missing first repository")?;
                            let right = selected(second).context("Missing second repository")?;
                            ensure!(
                                left.root != right.root
                                    && (left.worktree.is_none() || left.worktree != right.worktree),
                                "Shared writable target"
                            );
                            for step in &query.steps {
                                ensure!(
                                    step.depends_on.is_empty()
                                        && specialists(office, &query.group)
                                            .any(|team| team.group == step.group)
                                        && [&step.title, &step.instruction, &step.expected_result]
                                            .iter()
                                            .all(|text| !text.trim().is_empty())
                                        && attached.repositories.iter().any(|repo| !repo.read_only
                                            && Some(&repo.repository_id)
                                                == step.repository_id.as_ref()),
                                    "Invalid assignment"
                                );
                            }
                        }
                    }
                    "teams.resume" => verify_resume(plan, query)?,
                    "teams.handoff" => {
                        let expected = plan
                            .handoff_preview(query.transfer.clone())
                            .map_err(|_| anyhow::anyhow!("Assignment changed"))?;
                        ensure!(same(query, &expected)?, "Assignment changed");
                        if let Some(transfer) = &query.transfer {
                            ensure!(
                                office.teams.iter().any(|team| team.group == transfer.target
                                    && handoff_candidate(plan, team)),
                                "Unavailable target"
                            );
                        } else {
                            ensure!(plan.transfer.is_some(), "Missing transfer");
                        }
                    }
                    _ => anyhow::bail!("Unsupported action"),
                }
                if let Some(value) = preview {
                    ensure!(
                        query.check(value).is_ok()
                            && value
                                .teams
                                .first()
                                .is_some_and(|team| team.group == query.group)
                            && value.teams.len() == office.teams.len(),
                        "Different teams"
                    );
                    for team in &office.teams {
                        let shown = value
                            .teams
                            .iter()
                            .find(|item| item.group == team.group)
                            .context("Missing team")?;
                        ensure!(
                            team_matches(plan, query.action == "teams.handoff", team, shown)?,
                            "Role changed"
                        );
                    }
                    let expected = if query.action == "teams.start" {
                        query.steps.clone()
                    } else {
                        plan.steps.iter().map(|item| item.step.clone()).collect()
                    };
                    ensure!(same(&expected, &value.steps)?, "Steps changed");
                }
            }
        }
        if let Some(value) = preview {
            ensure!(
                value.allowed_actions == [value.action.as_str()],
                "Unexpected actions"
            );
            let source = match self {
                Self::Team(_) => state.attached.as_ref(),
                Self::Selection(_) => state.catalog.as_ref(),
            };
            if let Some(source) = source {
                if matches!(self, Self::Team(_)) {
                    ensure!(
                        value.repositories.len() == source.repositories.len(),
                        "Repository count changed"
                    );
                }
                let mut ids = std::collections::BTreeSet::new();
                for repo in &value.repositories {
                    let original = source
                        .repositories
                        .iter()
                        .find(|item| item.repository_id == repo.repository_id)
                        .context("Unknown repository")?;
                    ensure!(
                        ids.insert(&repo.repository_id)
                            && original.root == repo.root
                            && original.base_sha == repo.base_sha
                            && (!matches!(self, Self::Team(_))
                                || original.read_only == repo.read_only),
                        "Repository changed"
                    );
                }
            }
        }
        Ok(())
    }
}
impl Session {
    pub fn preview(&mut self, draft: Draft) -> Result<Preview> {
        self.proposal = None;
        ensure!(self.pending.is_none(), "Receipt pending");
        let state = self.read(Some(draft.task()))?;
        draft.validate(&state, None)?;
        let result = match &draft {
            Draft::Team(query) => self.connection.client.call(query.clone()),
            Draft::Selection(query) => self.connection.client.call(query.clone()),
        }
        .map_err(failure)?;
        self.check()?;
        draft.validate(&state, Some(&result))?;
        let pins = verify_copies(self.endpoint.is_remote(), &self.root, &result, None)?;
        self.proposal = Some((draft, result.clone(), pins));
        Ok(result)
    }
    pub fn pending(&self) -> Option<Uuid> {
        self.pending.as_ref().map(|command| command.operation().0)
    }
    pub fn discard_preview(&mut self) {
        self.proposal = None;
    }
    pub fn confirm(&mut self, selected: Option<&str>, id: &str) -> Result<()> {
        let (draft, preview, pins) = self.proposal.take().context("No preview")?;
        ensure!(
            selected == Some(draft.task()) && preview.preview_id == id && self.pending.is_none(),
            "Expired preview"
        );
        let state = self.read(Some(draft.task()))?;
        draft.validate(&state, Some(&preview))?;
        verify_copies(self.endpoint.is_remote(), &self.root, &preview, Some(&pins))?;
        let operation = OperationId(Uuid::new_v4());
        let command = match draft {
            Draft::Selection(query) => {
                SetRepositories::new(query, &preview, operation).map(Command::Selection)
            }
            Draft::Team(query) => match query.action.as_str() {
                "teams.start" => Start::new(query, &preview, operation).map(Command::Start),
                "teams.handoff" => Handoff::new(query, &preview, operation).map(Command::Handoff),
                "teams.resume" => Resume::new(query, &preview, operation).map(Command::Resume),
                _ => anyhow::bail!("Invalid action"),
            },
        }
        .map_err(|_| anyhow::anyhow!("Preview changed"))?;
        let collection = state
            .attached
            .as_ref()
            .is_some_and(|catalog| matches!(catalog.mode.as_deref(), Some("manual" | "agent")));
        self.send(command, collection)
    }
    pub fn stop(&mut self, shown: &Plan) -> Result<()> {
        self.proposal = None;
        let current = self
            .read(Some(&shown.task_id))?
            .plan
            .context("Missing plan")?;
        ensure!(same_attempt(shown, &current), "Run changed");
        self.send(
            Command::Stop(Stop {
                project_id: self.project_id.clone(),
                operation_id: OperationId(Uuid::new_v4()),
                task_id: shown.task_id.clone(),
                expected_revision: shown.revision,
                run_token: current.run_token.context("No run")?,
            }),
            false,
        )
    }
    fn send(&mut self, command: Command, collection: bool) -> Result<()> {
        self.check()?;
        ensure!(self.pending.is_none(), "Receipt pending");
        {
            let mut entries = self
                .receipts
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("Receipt store unavailable"))?;
            ensure!(
                !entries
                    .iter()
                    .any(|entry| entry.endpoint.same_profile(&self.endpoint)
                        && entry.directory.same_directory(&self.directory)),
                "Receipt pending"
            );
            super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
                .begin(&command.record().collection(collection))?;
            entries.push(Outstanding {
                endpoint: self.endpoint.clone(),
                directory: self.directory.clone(),
                scope: self.scope,
                command: command.clone(),
            });
        }
        self.pending = Some(command.clone());
        let client = &mut self.connection.client;
        let result = match command.clone() {
            Command::Selection(body) => client.call(body),
            Command::Start(body) => client.call(body),
            Command::Resume(body) => client.call(body),
            Command::Handoff(body) => client.call(body),
            Command::Stop(body) => client.call(body),
            Command::Approve(body) => client.call(body),
            Command::Answer(body) => client.call(body),
        };
        match result {
            Ok(receipt) => {
                command.check(&self.project_id, &receipt)?;
                self.finish_receipt()?;
                Ok(())
            }
            Err(error) => {
                if super::journal::rejected(&error) {
                    self.finish_receipt()?;
                }
                Err(failure(error))
            }
        }
    }
    fn finish_receipt(&mut self) -> Result<()> {
        let operation = self.pending().context("Missing operation")?;
        super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
            .finish(operation)?;
        self.receipts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt store unavailable"))?
            .retain(|entry| {
                entry.command.operation().0 != operation
                    || !entry.endpoint.same_profile(&self.endpoint)
                    || !entry.directory.matches(&self.root)
            });
        self.pending = None;
        Ok(())
    }
    pub fn recover(&mut self) -> Result<()> {
        self.check()?;
        let command = self.pending.clone().context("No pending command")?;
        let receipt = self
            .connection
            .client
            .call(OperationGet {
                project_id: self.project_id.clone(),
                operation_id: command.operation(),
            })
            .map_err(failure)?;
        command.check(&self.project_id, &receipt)?;
        self.finish_receipt()?;
        Ok(())
    }
}

impl Draft {
    pub fn choices(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::Selection(request) => vec![(
                if request.mode == "manual" {
                    "Manual selection"
                } else {
                    "Agent selection within the list"
                },
                request.mode.clone(),
            )],
            Self::Team(request) => {
                let mut lines = vec![
                    ("Team floor", request.group.clone()),
                    ("Dispatch", request.dispatch.clone()),
                ];
                if let Some(step) = request.step {
                    lines.push(("Continue from step", step.to_string()));
                }
                if request.action == "teams.handoff" {
                    lines.push(match &request.transfer {
                        None => ("Cancel transfer", String::new()),
                        Some(transfer) => match &transfer.steps {
                            None => ("Transfer remaining steps", transfer.target.clone()),
                            Some(indices) => (
                                "Assign selected steps",
                                format!(
                                    "{} → {}",
                                    indices
                                        .iter()
                                        .map(usize::to_string)
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                    transfer.target
                                ),
                            ),
                        },
                    });
                }
                lines
            }
        }
    }
}

impl Session {
    pub fn proposal(&self, state: &State) -> Option<(Draft, Preview)> {
        let (draft, preview, _) = self.proposal.as_ref()?;
        draft.validate(state, Some(preview)).ok()?;
        Some((draft.clone(), preview.clone()))
    }
}

fn verify_resume(plan: &Plan, query: &TeamPreview) -> Result<()> {
    let step = query.step.context("No resume point")?;
    let expected = plan
        .resume_preview(step)
        .map_err(|_| anyhow::anyhow!("Point no longer available"))?;
    ensure!(same(query, &expected)?, "Resume point changed");
    Ok(())
}
pub fn resume_label(plan: &Plan, step: usize) -> &'static str {
    if plan.steps.is_empty() {
        "Plan again"
    } else if plan.next_step.is_some_and(|next| step < next) {
        "Repeat on current files without rollback"
    } else if step == plan.steps.len() {
        "Checks and review only"
    } else {
        "Continue on current files without rollback. Unfinished edits remain."
    }
}
pub fn same_attempt(shown: &Plan, current: &Plan) -> bool {
    shown.project_id == current.project_id
        && shown.task_id == current.task_id
        && shown.revision.0 == current.revision.0
        && shown.run_token.is_some()
        && shown.run_token == current.run_token
        && allows(&current.allowed_actions, "tasks.stop")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example<T: serde::de::DeserializeOwned>(id: &str, field: &str) -> Result<T> {
        for line in
            include_str!("../../../../ferron/tests/fixtures/agent-hub/g07/examples.jsonl").lines()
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
    fn pending_receipt_survives_session_loss_only_for_the_original_directories() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir()?;
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700))?;
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let root = first.path().join("shop");
        let other = second.path().join("shop");
        std::fs::create_dir(&root)?;
        std::fs::create_dir(&other)?;
        let command = Command::Start(example("8", "params")?);
        let operation = command.operation().0;
        let receipts = Receipts::default();
        receipts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt lock"))?
            .push(Outstanding {
                endpoint: Endpoint::isolated("test", home.path())?,
                directory: Directory::capture(&root)?,
                scope: Scope::Teams,
                command,
            });
        let renewed = Endpoint::isolated("test", home.path())?;
        assert_eq!(receipts.operation(&renewed, &root)?, Some(operation));
        assert_eq!(receipts.operation(&renewed, &other)?, None);
        assert_eq!(
            receipts.operation(&Endpoint::isolated("other", home.path())?, &root)?,
            None
        );
        std::fs::rename(&root, first.path().join("previous"))?;
        std::fs::create_dir(&root)?;
        assert_eq!(receipts.operation(&renewed, &root)?, None);
        Ok(())
    }
    #[test]
    fn ssh_indicators_require_matching_catalog_and_task() -> Result<()> {
        let absolute = |path: &str| {
            if cfg!(windows) {
                format!("C:{path}")
            } else {
                path.to_owned()
            }
        };
        let mut catalog: Catalog = serde_json::from_value(
            serde_json::json!({"project_id":"A","task_id":null,"revision":null,"rules_revision":"1","mode":null,"allowed_actions":[],"repositories":[{"repository_id":"one","root":absolute("/work/a"),"worktree":null,"branch":null,"base_sha":null,"read_only":false,"complete":true,"checks":[],"changes":[]}]}),
        )?;
        let mut attached = catalog.clone();
        attached.task_id = Some("7".into());
        let repo = attached
            .repositories
            .first_mut()
            .context("missing repository")?;
        repo.worktree = Some(absolute("/copies/a"));
        let repo = repo.clone();
        let mut state = State {
            sample: None,
            selected: Some("7".into()),
            cards: vec![],
            requests: vec![],
            office: None,
            plan: None,
            catalog: Some(catalog.clone()),
            attached: Some(attached),
        };
        let work = absolute("/work");
        let parent = Path::new(&work);
        assert!(state.ssh_copy_confirmed(parent, "7", &repo));
        assert!(!state.ssh_copy_confirmed(parent, "8", &repo));
        assert!(!state.ssh_copy_confirmed(Path::new(&absolute("/other")), "7", &repo));
        catalog
            .repositories
            .first_mut()
            .context("missing repository")?
            .root = absolute("/work/b");
        state.catalog = Some(catalog);
        assert!(!state.ssh_copy_confirmed(parent, "7", &repo));
        Ok(())
    }

    #[test]
    fn snapshot_refresh_excludes_revocation_and_unsupported_protocol() {
        for kind in [
            Kind::Unavailable,
            Kind::StaleRevision,
            Kind::StaleRules,
            Kind::StaleResult,
            Kind::StaleRun,
        ] {
            assert!(read_failure(hub_client::Error::Protocol(kind)).is::<ChangedSnapshot>());
        }
        for kind in [
            Kind::AccessDenied,
            Kind::WrongProject,
            Kind::Expired,
            Kind::Unsupported,
            Kind::OutcomeUnknown,
        ] {
            assert!(!read_failure(hub_client::Error::Protocol(kind)).is::<ChangedSnapshot>());
        }
    }
    #[test]
    fn pi_approval_change_invalidates_the_roster_even_at_same_thinking_level() -> Result<()> {
        let mut preview: Preview = example("7", "result")?;
        let role = preview
            .teams
            .first_mut()
            .context("Team")?
            .roles
            .first_mut()
            .context("Role")?;
        role.backend = "pi".into();
        role.mode = Some("high".into());
        role.effective = Some(hub_protocol::effective::Effective {
            mode: "high".into(),
            approval: "default".into(),
            effort: None,
            network: true,
            source_writable: true,
        });
        let mut planned = preview.teams.clone();
        planned.reverse();
        check_roles(&preview.teams, &planned)?;
        planned
            .last_mut()
            .context("Team")?
            .roles
            .first_mut()
            .context("Role")?
            .effective
            .as_mut()
            .context("Policy")?
            .approval = "yolo".into();
        assert!(check_roles(&preview.teams, &planned).is_err());
        Ok(())
    }

    #[test]
    fn legacy_team_permissions_do_not_authorize_multi_role_execution() -> Result<()> {
        let mut plan: Plan = example("18", "result")?;
        plan.allowed_actions = ["teams.start", "teams.resume", "teams.handoff", "tasks.stop"]
            .map(String::from)
            .to_vec();
        restrict_team_actions(&mut plan, true);
        assert_eq!(plan.allowed_actions, ["tasks.stop"]);
        restrict_team_actions(&mut plan, false);
        assert!(plan.allowed_actions.is_empty());
        restrict_team_actions(&mut plan, true);
        assert!(plan.allowed_actions.is_empty());
        Ok(())
    }

    #[test]
    fn handoff_only_normalizes_own_busy_floor() -> Result<()> {
        let plan: Plan = example("18", "result")?;
        let preview: Preview = example("7", "result")?;
        let mut shown = preview.teams.first().context("Floor")?.clone();
        shown.group = plan.group.clone().context("Group")?;
        let mut listed = shown.clone();
        listed.available = false;
        listed.reason = Some("busy".into());
        assert!(team_matches(&plan, true, &listed, &shown)?);
        assert!(!team_matches(&plan, false, &listed, &shown)?);
        shown.roles.first_mut().context("Role")?.backend = "changed".into();
        assert!(!team_matches(&plan, true, &listed, &shown)?);
        listed.group = "foreign".into();
        assert!(!handoff_candidate(&plan, &listed));
        Ok(())
    }
    #[test]
    fn unknown_progress_never_authorizes_a_plan_change() -> Result<()> {
        let mut plan: Plan = example("18", "result")?;
        assert!(known_plan(&plan));
        plan.steps.first_mut().context("Step")?.state = "future_state".into();
        assert!(!known_plan(&plan));
        Ok(())
    }
    #[test]
    fn previews_are_bound_to_the_selected_card() -> Result<()> {
        for draft in [
            Draft::Team(example("13", "params")?),
            Draft::Selection(example("5", "params")?),
        ] {
            let current = Some(draft.task());
            let different = Some("987654");
            assert!(draft.matches_task(current, current, current));
            assert!(!draft.matches_task(different, current, current));
            assert!(!draft.matches_task(current, different, current));
            assert!(!draft.matches_task(current, current, different));
            assert!(!draft.matches_task(None, None, None));
        }
        Ok(())
    }
    #[test]
    fn exact_choices_are_visible_before_consent() -> Result<()> {
        let mut selection: RepositoryPreview = example("5", "params")?;
        assert_eq!(
            Draft::Selection(selection.clone()).choices(),
            [("Manual selection", "manual".into())]
        );
        selection.mode = "agent".into();
        assert_eq!(
            Draft::Selection(selection).choices(),
            [("Agent selection within the list", "agent".into())]
        );
        let request = Draft::Team(example("13", "params")?);
        assert_eq!(
            request.choices(),
            [
                ("Team floor", "north".into()),
                ("Dispatch", "parallel".into()),
                ("Continue from step", "1".into())
            ]
        );
        let plan: Plan = example("18", "result")?;
        for (transfer, title, detail) in [
            (None, "Cancel transfer", ""),
            (
                Some(Transfer {
                    target: "south".into(),
                    steps: None,
                }),
                "Transfer remaining steps",
                "south",
            ),
            (
                Some(Transfer {
                    target: "south".into(),
                    steps: Some(vec![1]),
                }),
                "Assign selected steps",
                "1 → south",
            ),
        ] {
            let query = plan
                .handoff_preview(transfer)
                .map_err(|_| anyhow::anyhow!("Invalid sample"))?;
            assert_eq!(
                Draft::Team(query).choices().last(),
                Some(&(title, detail.to_owned()))
            );
        }
        Ok(())
    }
    #[test]
    fn only_offered_resume_points_survive_confirmation() -> Result<()> {
        let mut plan: Plan = example("19", "result")?;
        assert_eq!(plan.resume_steps, [2, 1, 0]);
        for step in &plan.resume_steps {
            let query = plan
                .resume_preview(*step)
                .map_err(|_| anyhow::anyhow!("Missing point"))?;
            verify_resume(&plan, &query)?;
        }
        assert_eq!(resume_label(&plan, 2), "Checks and review only");
        assert_eq!(
            resume_label(&plan, 0),
            "Repeat on current files without rollback"
        );
        let earlier = plan
            .resume_preview(1)
            .map_err(|_| anyhow::anyhow!("Missing point"))?;
        plan.resume_steps.truncate(1);
        assert!(verify_resume(&plan, &earlier).is_err());
        let planning: Plan = example("20", "result")?;
        assert!(planning.resume_preview(0).is_ok());
        assert_eq!(resume_label(&planning, 0), "Plan again");
        Ok(())
    }
    #[test]
    fn team_resume_keeps_plan() -> Result<()> {
        let mut gap: Plan = example("19", "result")?;
        gap.steps.first_mut().context("Step")?.state = "pending".into();
        gap.next_step = Some(0);
        gap.resume_steps = vec![0];
        assert_eq!(
            resume_label(&gap, 0),
            "Continue on current files without rollback. Unfinished edits remain."
        );
        let saved = serde_json::to_value(&gap.steps)?;
        let resume = gap
            .resume_preview(0)
            .map_err(|_| anyhow::anyhow!("Missing resume"))?;
        assert_eq!(resume.step, Some(0));
        assert!(resume.steps.is_empty());
        verify_resume(&gap, &resume)?;
        assert!(gap.resume_preview(1).is_err());
        assert_eq!(resume.action, "teams.resume");
        assert_eq!(resume.task_id, gap.task_id);
        assert_eq!(resume.expected_revision.0, gap.revision.0);
        assert_eq!(gap.steps.get(1).context("Second step")?.state, "completed");
        assert_eq!(serde_json::to_value(&gap.steps)?, saved);
        let mut replacement = resume;
        replacement.steps = gap
            .steps
            .iter()
            .map(|progress| progress.step.clone())
            .collect();
        assert!(verify_resume(&gap, &replacement).is_err());
        Ok(())
    }
    #[test]
    fn stop_and_transfer_do_not_follow_a_replaced_or_claimed_attempt() -> Result<()> {
        let mut plan: Plan = example("18", "result")?;
        let original = plan.clone();
        assert!(same_attempt(&original, &plan));
        plan.run_token = Some(hub_protocol::RunToken("different".into()));
        assert!(!same_attempt(&original, &plan));
        for indices in [vec![], vec![0], vec![1, 1], vec![2]] {
            assert!(
                plan.handoff_preview(Some(Transfer {
                    target: "south".into(),
                    steps: Some(indices)
                }))
                .is_err()
            );
        }
        plan.steps.last_mut().context("Missing step")?.state = "completed".into();
        assert!(
            plan.handoff_preview(Some(Transfer {
                target: "south".into(),
                steps: Some(vec![1])
            }))
            .is_err()
        );
        plan.steps.clear();
        assert!(
            plan.handoff_preview(Some(Transfer {
                target: "south".into(),
                steps: None
            }))
            .is_ok()
        );
        Ok(())
    }
}

#[derive(Clone)]
pub enum Response {
    Approve(bool),
    Answers(Vec<String>),
}
impl Session {
    pub fn respond(&mut self, shown: Pending, reply: Response) -> Result<()> {
        self.proposal = None;
        let state = self.read(Some(&shown.task_id))?;
        let item = state
            .requests
            .iter()
            .find(|item| item.request_id == shown.request_id)
            .context("Expired request")?;
        ensure!(
            same(item, &shown)? && super::agent_hub::tasks::unexpired(item),
            "Request changed"
        );
        let project_id = self.project_id.clone();
        let expected_revision = item.revision.context("No revision")?;
        let operation_id = OperationId(Uuid::new_v4());
        let Pending {
            request_id,
            task_id,
            run_token,
            ..
        } = shown;
        let command = match reply {
            Response::Approve(allow) => {
                ensure!(
                    item.kind == Decision::Approval
                        && (!allow
                            || [&item.command, &item.cwd, &item.initiator]
                                .iter()
                                .all(|field| field
                                    .as_ref()
                                    .is_some_and(|text| !text.trim().is_empty()))),
                    "Incomplete approval"
                );
                Command::Approve(hub_protocol::Approve {
                    project_id,
                    task_id,
                    run_token,
                    operation_id,
                    request_id,
                    expected_revision,
                    allow,
                })
            }
            Response::Answers(mut answers) => {
                ensure!(
                    item.kind == Decision::Question
                        && answers.len() == item.questions.len()
                        && (1..=8).contains(&answers.len())
                        && answers
                            .iter()
                            .all(|value| !value.trim().is_empty() && value.len() <= 16384),
                    "Missing answer"
                );
                let answer = if answers.len() == 1 {
                    hub_protocol::QuestionReply::Single(answers.remove(0))
                } else {
                    hub_protocol::QuestionReply::Group(answers)
                };
                Command::Answer(hub_protocol::Answer {
                    project_id,
                    task_id,
                    run_token,
                    operation_id,
                    request_id,
                    expected_revision,
                    answer,
                })
            }
        };
        self.send(command, false)
    }
}
