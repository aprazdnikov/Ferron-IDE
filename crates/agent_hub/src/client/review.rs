use super::{
    connection::{Connection, Endpoint},
    git_preview::failure,
};
use crate::memory::Directory;
use anyhow::{Context, Result, ensure};
pub use hub_protocol::review::{self as wire, Scope, Side, State};
use hub_protocol::{
    AccessRequest, AccessState, AccessStatus, OperationGet, OperationId, ProjectId, Receipt,
    Resolve, TaskStatus,
};
pub use hub_protocol::{Attempt, RunState};
use sha2::{Digest, Sha256};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewIssue {
    FileUnavailable,
    ReadAgain,
    UnknownOutcome,
    CommentLimit,
    InvalidComment,
}
impl std::fmt::Display for ReviewIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}
impl std::error::Error for ReviewIssue {}
fn review_error(error: hub_client::Error) -> anyhow::Error {
    match &error {
        hub_client::Error::Remote(remote)
            if remote.data.kind == hub_protocol::Kind::StaleResult =>
        {
            ReviewIssue::ReadAgain.into()
        }
        _ => failure(error),
    }
}
pub fn readable(item: &wire::Artifact) -> bool {
    item.kind != "output_unavailable"
        && item.sha256.len() == 64
        && item.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        && item.size <= 8 * 1024 * 1024
}
pub struct Session {
    binding: String,
    repository: String,
    #[cfg(feature = "git-ipc-test")]
    fixture: Fixture,
    endpoint: Endpoint,
    connection: Connection,
    root: PathBuf,
    directory: super::ssh::Location,
    project: ProjectId,
    valid: Arc<AtomicBool>,
}
#[derive(Clone, Debug)]
pub struct ResultView {
    pub summary: wire::Summary,
    pub delta: wire::Patch,
    pub all: wire::Patch,
    pub report: wire::Report,
}
fn saved_summary(summary: &wire::Summary) -> Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(&(
        &summary.snapshot_id,
        &summary.attempt,
        &summary.actual_root,
        &summary.root_identity,
        &summary.mode,
        &summary.started_at,
        &summary.finished_at,
        &summary.summary,
        &summary.files,
        &summary.attachments,
        &summary.sha,
        &summary.base,
        &summary.branch,
        summary.run_delta,
        summary.all_changes,
    ))?)
    .into())
}
fn identity_matches(path: &Path, identity: &wire::RootIdentity) -> bool {
    #[cfg(target_os = "linux")]
    let physical = std::fs::symlink_metadata(path).map(|metadata| {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    });
    #[cfg(not(target_os = "linux"))]
    let physical = hub_client::local::identity(path);
    physical.ok() == Some((identity.device.0, identity.inode.0))
        && std::fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata
                    .created()
                    .ok()
                    .and_then(|created| created.duration_since(std::time::UNIX_EPOCH).ok())
                    .is_some_and(|age| age.as_nanos() == u128::from(identity.birth_ns.0))
        })
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn same_path_and_branch_do_not_identify_a_recreated_copy() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let parent = tempfile::tempdir()?;
    let path = parent.path().join("checkout");
    std::fs::create_dir(&path)?;
    let metadata = path.metadata()?;
    let mut identity = wire::RootIdentity {
        device: hub_protocol::Counter(metadata.dev()),
        inode: hub_protocol::Counter(metadata.ino()),
        birth_ns: hub_protocol::Counter(
            metadata
                .created()?
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
                .try_into()?,
        ),
    };
    assert!(identity_matches(&path, &identity));
    identity.birth_ns.0 ^= 1;
    assert!(!identity_matches(&path, &identity));
    identity.birth_ns.0 ^= 1;
    std::fs::rename(&path, parent.path().join("old"))?;
    std::fs::create_dir(&path)?;
    assert!(!identity_matches(&path, &identity));
    Ok(())
}

impl ResultView {
    pub fn checkout_matches(&self, _path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return self
            .summary
            .root_identity
            .as_ref()
            .is_some_and(|identity| identity_matches(_path, identity));
        #[cfg(not(target_os = "linux"))]
        false
    }

    pub fn key(&self) -> (String, u32, String) {
        (
            self.summary.task_id.clone(),
            self.summary.run.get(),
            self.summary.snapshot_id.clone(),
        )
    }
    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(&(
            saved_summary(&self.summary)?,
            &self.delta.text,
            &self.delta.files,
            self.delta.state,
            &self.all.text,
            &self.all.files,
            self.all.state,
            &self.report.checks,
            &self.report.review,
        ))?)
        .into())
    }

    pub fn allows(&self, method: &str) -> bool {
        !(self.summary.mode == "isolated" && matches!(method, "review.preview" | "tasks.rework"))
            && self.summary.attempt.state != hub_protocol::RunState::Unknown
            && self
                .summary
                .allowed_actions
                .iter()
                .any(|name| name == method)
    }
}
macro_rules! address{
 ($kind:ident,$item:ident $(,$field:ident:$value:expr)*)=>{
 wire::$kind{project_id:$item.project_id.clone(),task_id:$item.task_id.clone(),run:$item.run,snapshot_id:$item.snapshot_id.clone(),$($field:$value),*}
 };
}
#[derive(Clone)]
pub struct Pending {
    pub operation: Uuid,
    task: String,
    revision: u64,
    run: u32,
    command: Option<wire::Rework>,
    rework: bool,
}
impl Pending {
    pub fn origin(&self) -> (&str, u32) {
        (&self.task, self.run)
    }

    pub fn new(summary: &wire::Summary, rework: bool) -> Self {
        Self {
            operation: Uuid::new_v4(),
            task: summary.task_id.clone(),
            revision: summary.revision.0,
            run: summary.run.get(),
            command: None,
            rework,
        }
    }
    fn matches(&self, receipt: &Receipt) -> bool {
        receipt.operation_id.0 == self.operation
            && receipt.task.task_id == self.task
            && Some(receipt.task.revision.0) == self.revision.checked_add(1)
            && if self.rework {
                receipt.active.as_ref().is_some_and(|active| {
                    active.task_id == self.task
                        && active
                            .run
                            .is_some_and(|run| Some(run.get()) == self.run.checked_add(1))
                })
            } else {
                receipt.active.is_none() && receipt.task.status == TaskStatus::Accepted
            }
    }
}
pub struct Confirmation {
    plan: wire::Plan,
    issued: Instant,
}
impl Confirmation {
    pub fn execution(&self) -> Option<&wire::Execution> {
        self.plan.execution.as_ref()
    }
    pub fn prompt(&self) -> &str {
        &self.plan.prompt
    }
}
pub(super) trait RootGuard {
    fn same_root(&self, reported: &str, requested: &str) -> bool {
        super::agent_hub::matches_root(reported, requested)
    }
    fn matches(&self, path: &Path) -> bool;
}
impl RootGuard for Directory {
    fn matches(&self, path: &Path) -> bool {
        self.matches(path)
    }
}
impl RootGuard for super::ssh::Location {
    fn same_root(&self, reported: &str, requested: &str) -> bool {
        match self {
            Self::Host(..) => reported == requested,
            Self::Disk(_) => super::agent_hub::matches_root(reported, requested),
        }
    }
    fn matches(&self, path: &Path) -> bool {
        self.matches(path)
    }
}
fn exact_grant(grant: &hub_protocol::Access, actions: &[String]) -> bool {
    grant.state == AccessState::Granted && grant.actions == actions
}

pub(super) fn grant(
    connection: &mut Connection,
    root: &Path,
    directory: &impl RootGuard,
    valid: &AtomicBool,
    actions: Vec<String>,
) -> Result<(hub_protocol::Resolved, String)> {
    let path = root.to_str().context("Invalid root")?.to_owned();
    ensure!(
        valid.load(Ordering::Acquire) && directory.matches(root),
        "Access revoked"
    );
    let query = AccessRequest {
        root: path.clone(),
        operation_id: OperationId(Uuid::new_v4()),
        actions: actions.clone(),
    };
    let request = connection
        .request_extension_access(query)
        .map_err(failure)?;
    let _pending = connection.pending(&request.request_id, &actions)?;
    let client = &mut connection.client;
    let deadline = request
        .deadline
        .as_deref()
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()?;
    let grant = loop {
        ensure!(
            valid.load(Ordering::Acquire)
                && directory.matches(root)
                && deadline.is_none_or(|end| chrono::DateTime::<chrono::Utc>::from(
                    std::time::SystemTime::now()
                ) < end),
            "Access expired"
        );
        let status = client
            .call(AccessStatus {
                request_id: request.request_id.clone(),
            })
            .map_err(failure)?;
        if status.state != AccessState::Pending {
            break status;
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    ensure!(exact_grant(&grant, &actions), "Access denied");
    let resolved = client
        .call(Resolve { root: path.clone() })
        .map_err(failure)?;
    ensure!(
        resolved.confirmed
            && directory.same_root(&resolved.canonical_root, &path)
            && directory.same_root(&resolved.actual_root, &path)
            && grant.project_id.as_ref() == Some(&resolved.project_id),
        "Wrong project"
    );
    Ok((resolved, grant.binding_id.context("Missing Hub binding")?))
}

#[derive(serde::Serialize)]
pub enum ReadOnlyResult {
    Git(Box<wire::Summary>, Option<Box<SnapshotDetails>>),
    Workspace {
        task: String,
        run: u32,
        operation: OperationId,
        text: String,
    },
}

#[derive(serde::Serialize)]
pub struct SnapshotDetails {
    pub delta: wire::Patch,
    pub all: wire::Patch,
    pub report: wire::Report,
}

fn snapshot_supported(hello: &hub_protocol::Welcome, mode: &str) -> bool {
    mode == "shared"
        && super::connection::summary_review(hello)
        && ["review.snapshot.read", "execution.shared"]
            .iter()
            .all(|required| hello.capabilities.iter().any(|name| name == required))
}

fn snapshot_attachment(
    hello: &hub_protocol::Welcome,
    summary: &wire::Summary,
    index: usize,
) -> bool {
    snapshot_supported(hello, &summary.mode)
        && hello
            .capabilities
            .iter()
            .any(|name| name == "review.snapshot.file")
        && summary.allowed_actions.is_empty()
        && summary.attachments.get(index).is_some_and(|item| {
            matches!(item.kind.as_str(), "old" | "new")
                && readable(item)
                && item.size <= 98304
                && !item.path.is_empty()
                && !item.path.chars().any(char::is_control)
                && summary
                    .attachments
                    .iter()
                    .filter(|other| other.id == item.id)
                    .count()
                    == 1
                && summary.files.iter().any(|file| {
                    let expected = if item.kind == "old" {
                        file.old_path.as_ref().unwrap_or(&file.path)
                    } else {
                        &file.path
                    };
                    *expected == item.path
                })
        })
}

fn read_snapshot<R: std::io::BufRead, W: std::io::Write>(
    client: &mut hub_client::Client<R, W>,
    summary: &wire::Summary,
    check: impl Fn() -> Result<()>,
) -> Result<SnapshotDetails> {
    check()?;
    let delta = client
        .call(address!(Diff,summary,scope:Scope::RunDelta))
        .map_err(review_error)?;
    ensure!(
        delta.state == summary.run_delta
            && delta.files.len() == summary.files.len()
            && delta
                .files
                .iter()
                .zip(&summary.files)
                .all(|(actual, expected)| actual.path == expected.path
                    && actual.old_path == expected.old_path
                    && actual.binary == expected.binary
                    && actual.status == expected.status),
        ReviewIssue::ReadAgain
    );
    check()?;
    let all = client
        .call(address!(Diff,summary,scope:Scope::AllChanges))
        .map_err(review_error)?;
    ensure!(all.state == summary.all_changes, ReviewIssue::ReadAgain);
    check()?;
    let report = client
        .call(address!(Checks, summary))
        .map_err(review_error)?;
    check()?;
    Ok(SnapshotDetails { delta, all, report })
}

fn subscribe_for_selection<R: std::io::BufRead, W: std::io::Write>(
    client: &mut hub_client::Client<R, W>,
    project: &ProjectId,
    task: &str,
    run: u32,
) -> Result<()> {
    client.subscribe(project.clone()).map_err(failure)?;
    ensure!(
        client.view().is_some_and(|view| view.project_id == *project
            && view
                .results
                .iter()
                .any(|attempt| attempt.task_id == task && attempt.run.get() == run)),
        ReviewIssue::ReadAgain
    );
    Ok(())
}

#[test]
fn explicit_reselection_resubscribes_after_stale_result_but_cannot_restore_revoked_access()
-> Result<()> {
    use hub_protocol::{GetTask, Kind};
    use serde_json::json;
    for kind in [Kind::StaleResult, Kind::AccessDenied] {
        let project = ProjectId("p".into());
        let hello = json!({"version":"1.0","app_version":"1.6","capabilities":["tasks.read"],"limits":{"frame_bytes":1048576,"prompt_bytes":16384,"title_bytes":256}});
        let grant = json!({"request_id":"r","state":"granted","actions":["tasks.read"],"project_id":"p","binding_id":"handle"});
        let view = json!({"project_id":"p","tasks":[],"active":[],"pending":[],"results":[{"task_id":"task","run":1,"step":1,"state":"completed","retry_of":null,"rework_of":null}],"queue":[],"cursor":{"epoch":"test","seq":"1"}});
        let mut input = Vec::new();
        for (index, result) in [hello, grant, view.clone(), serde_json::Value::Null, view]
            .into_iter()
            .enumerate()
        {
            let frame = if result.is_null() {
                json!({"jsonrpc":"2.0","id":"4","error":{"code":-32000,"message":"Request rejected","data":{"kind":kind}}})
            } else {
                json!({"jsonrpc":"2.0","id":(index+1).to_string(),"result":result})
            };
            hub_protocol::write(&mut input, &frame)?;
        }
        let mut output = Vec::new();
        let mut client = hub_client::Client::new(input.as_slice(), &mut output);
        client.hello().map_err(failure)?;
        client
            .call(AccessRequest {
                root: "/project".into(),
                actions: vec!["tasks.read".into()],
                operation_id: OperationId(Uuid::new_v4()),
            })
            .map_err(failure)?;
        subscribe_for_selection(&mut client, &project, "task", 1)?;
        assert!(
            matches!(client.call(GetTask{project_id:project.clone(),task_id:"task".into()}),Err(hub_client::Error::Remote(error)) if error.data.kind==kind)
        );
        assert!(client.view().is_none());
        let retry = subscribe_for_selection(&mut client, &project, "task", 1);
        assert_eq!(retry.is_ok(), kind == Kind::StaleResult);
        assert_eq!(client.view().is_some(), kind == Kind::StaleResult);
        drop(client);
        let requests = String::from_utf8(output)?;
        assert_eq!(
            requests.matches("events.subscribe").count(),
            if kind == Kind::StaleResult { 2 } else { 1 }
        );
        assert_eq!(requests.matches("access.request").count(), 1);
    }
    Ok(())
}

fn workspace_attempt(expected: &Attempt, attempts: &[Attempt]) -> Result<OperationId> {
    let last = attempts.last().context("Missing Workspace attempt")?;
    ensure!(
        matches!(expected.state, RunState::Completed)
            && matches!(last.state, RunState::Completed)
            && last.task_id == expected.task_id
            && last.run == expected.run
            && last.operation_id == expected.operation_id,
        ReviewIssue::ReadAgain
    );
    last.operation_id
        .clone()
        .context("Unconfirmed Workspace attempt")
}

#[test]
fn workspace_requires_the_last_completed_confirmed_attempt() -> Result<()> {
    let mut attempt = Attempt {
        operation_id: Some(OperationId(Uuid::new_v4())),
        task_id: "task".into(),
        run: NonZeroU32::MIN,
        step: NonZeroU32::MIN,
        state: RunState::Completed,
        retry_of: None,
        rework_of: None,
    };
    let selected = attempt.clone();
    assert!(workspace_attempt(&selected, std::slice::from_ref(&attempt)).is_ok());
    attempt.run = NonZeroU32::new(2).context("run")?;
    assert!(workspace_attempt(&selected, &[selected.clone(), attempt.clone()]).is_err());
    attempt.run = selected.run;
    attempt.state = RunState::Failed;
    assert!(workspace_attempt(&selected, std::slice::from_ref(&attempt)).is_err());
    attempt.state = RunState::Completed;
    attempt.operation_id = Some(OperationId(Uuid::new_v4()));
    assert!(workspace_attempt(&selected, std::slice::from_ref(&attempt)).is_err());
    attempt.operation_id = None;
    assert!(workspace_attempt(&attempt, std::slice::from_ref(&attempt)).is_err());
    Ok(())
}

impl Session {
    #[cfg(feature = "git-ipc-test")]
    pub fn connect(home: &Path, root: &Path, valid: Arc<AtomicBool>) -> Result<Self> {
        ensure!(
            home.is_absolute()
                && home.canonicalize()? == home
                && home.join("A/магазин") == root
                && root.canonicalize()? == root,
            "Wrong fixture"
        );
        let trace = home.join("trace");
        let endpoint = Endpoint::isolated(
            "review",
            if std::env::var_os("FERRON_TEST_REVIEW_TRACE").is_some()
                && home.join("review-stand").is_file()
            {
                &trace
            } else {
                home
            },
        )?;
        Self::open(endpoint, root, valid)
    }
    pub fn open(endpoint: Endpoint, root: &Path, valid: Arc<AtomicBool>) -> Result<Self> {
        let directory = endpoint.guard(root)?;
        ensure!(valid.load(Ordering::Acquire), "Access revoked");
        let mut connection = endpoint.connect_review()?;
        let actions = [
            "tasks.read",
            "tasks.write",
            "messages",
            "interactions",
            "git.prepare",
            "review",
        ]
        .into_iter()
        .filter(|name| !endpoint.is_working() || !matches!(*name, "messages" | "interactions"))
        .map(String::from)
        .collect::<Vec<_>>();
        let (resolved, binding) = grant(&mut connection, root, &directory, &valid, actions)?;
        let mut session = Self {
            endpoint,
            connection,
            binding,
            repository: resolved.repository_id,
            #[cfg(feature = "git-ipc-test")]
            fixture: Fixture::default(),
            project: resolved.project_id,
            directory,
            root: root.into(),
            valid,
        };
        session.refresh()?;
        Ok(session)
    }
    fn check(&self) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.valid.load(Ordering::Acquire) && self.directory.matches(&self.root),
            "Review access changed"
        );
        Ok(())
    }
    pub fn revoke(&mut self) -> Result<()> {
        self.check()?;
        self.connection
            .client
            .call(hub_protocol::Revoke {
                project_id: self.project.clone(),
                binding_id: self.binding.clone(),
                operation_id: OperationId(Uuid::new_v4()),
            })
            .map_err(failure)?;
        self.valid.store(false, Ordering::Release);
        Ok(())
    }
    pub fn refresh(&mut self) -> Result<()> {
        self.check()?;
        self.connection
            .client
            .subscribe(self.project.clone())
            .map_err(failure)
    }
    pub fn runs(&self) -> Result<Vec<(String, u32)>> {
        self.check()?;
        Ok(self
            .connection
            .client
            .view()
            .context("Subscription required")?
            .results
            .iter()
            .map(|attempt| (attempt.task_id.clone(), attempt.run.get()))
            .collect())
    }
    pub fn verify_repeat(&mut self, view: &ResultView) -> Result<()> {
        self.check()?;
        ensure!(
            view.summary.mode != "isolated",
            super::git_preview::NO_SOURCE_PROTECTION
        );
        let original = &view.summary;
        ensure!(
            self.connection
                .welcome()
                .capabilities
                .iter()
                .any(|cap| cap == "review.checkout"),
            "Checkout verification unavailable"
        );
        let checkout = original.checkout.as_ref().context("Missing checkout")?;
        ensure!(
            original.project_id == self.project
                && Path::new(&checkout.project_root) == self.root
                && original.repository_id.as_ref() == Some(&self.repository)
                && original.root_identity.is_some()
                && matches!(
                    (
                        original.mode.as_str(),
                        checkout.worktree == checkout.project_root
                    ),
                    ("shared", true) | ("isolated", false)
                ),
            "Wrong checkout"
        );
        let current = self
            .connection
            .client
            .call(wire::Get {
                project_id: self.project.clone(),
                task_id: original.task_id.clone(),
                run: original.run,
            })
            .map_err(review_error)?;
        self.check()?;
        let fresh = current.checkout.as_ref().context("Unregistered checkout")?;
        ensure!(
            current.project_id == self.project
                && current.revision.0 == original.revision.0
                && current.rules_revision.0 == original.rules_revision.0
                && current.repository_id == original.repository_id
                && saved_summary(&current)? == saved_summary(original)?
                && fresh.project_root == checkout.project_root
                && fresh.worktree == checkout.worktree
                && fresh.branch == checkout.branch
                && fresh.base_sha == checkout.base_sha
                && fresh.head_sha == checkout.head_sha,
            "Checkout changed"
        );
        Ok(())
    }

    pub fn summary_only(&self) -> bool {
        self.endpoint.is_working()
            && !self.endpoint.is_remote()
            && super::connection::restricted_execution(self.connection.welcome())
    }
    fn checked_summary(&mut self, task: &str, run: u32) -> Result<ReadOnlyResult> {
        ensure!(
            self.summary_only() && super::connection::summary_review(self.connection.welcome()),
            "Review unavailable"
        );
        self.check()?;
        let expected = self
            .connection
            .client
            .view()
            .and_then(|view| {
                view.results
                    .iter()
                    .find(|attempt| attempt.task_id == task && attempt.run.get() == run)
            })
            .context("Unknown attempt")?
            .clone();
        let detail = self
            .connection
            .client
            .call(hub_protocol::GetTask {
                project_id: self.project.clone(),
                task_id: task.into(),
            })
            .map_err(review_error)?;
        self.check()?;
        ensure!(
            detail.project_id == self.project && detail.task.opinion_of.is_none(),
            ReviewIssue::ReadAgain
        );
        if detail.git_mode.as_deref() == Some("workspace") {
            ensure!(detail.prepared.is_none(), ReviewIssue::ReadAgain);
            let operation = workspace_attempt(&expected, &detail.attempts)?;
            let text = detail
                .workspace_result
                .filter(|text| !text.trim().is_empty())
                .context("Workspace result unavailable")?;
            return Ok(ReadOnlyResult::Workspace {
                task: task.into(),
                run,
                operation,
                text,
            });
        }
        ensure!(
            matches!(detail.git_mode.as_deref(), Some("shared" | "isolated"))
                && detail.workspace_result.is_none(),
            ReviewIssue::ReadAgain
        );
        let summary = self
            .connection
            .client
            .call(wire::Get {
                project_id: self.project.clone(),
                task_id: task.into(),
                run: NonZeroU32::new(run).context("Missing run")?,
            })
            .map_err(review_error)?;
        self.check()?;
        let checkout = summary
            .checkout
            .as_ref()
            .context("Missing verified checkout")?;
        let copy = Path::new(&checkout.worktree);
        ensure!(
            summary.project_id == self.project
                && summary.repository_id.as_ref() == Some(&self.repository)
                && summary.allowed_actions.is_empty()
                && summary.attempt.operation_id == expected.operation_id
                && detail.git_mode.as_ref() == Some(&summary.mode)
                && super::agent_hub::matches_root(
                    &checkout.project_root,
                    self.root.to_str().context("Invalid root")?
                )
                && crate::memory::physical_path(copy).is_ok()
                && matches!(summary.mode.as_str(), "shared" | "isolated")
                && (summary.mode == "shared") == self.directory.matches(copy)
                && summary
                    .root_identity
                    .as_ref()
                    .is_some_and(|identity| identity_matches(copy, identity)),
            ReviewIssue::ReadAgain
        );
        let details = if snapshot_supported(self.connection.welcome(), &summary.mode) {
            ensure!(expected.operation_id.is_some(), ReviewIssue::ReadAgain);
            let identity = summary
                .root_identity
                .as_ref()
                .context("Missing checkout identity")?;
            let details = read_snapshot(&mut self.connection.client, &summary, || {
                self.endpoint.validate()?;
                ensure!(
                    self.valid.load(Ordering::Acquire)
                        && self.directory.matches(copy)
                        && identity_matches(copy, identity),
                    ReviewIssue::ReadAgain
                );
                Ok(())
            })?;
            Some(Box::new(details))
        } else {
            None
        };
        Ok(ReadOnlyResult::Git(Box::new(summary), details))
    }
    pub fn recheck_summary(&mut self, previous: &ReadOnlyResult) -> Result<()> {
        let (task, run) = match previous {
            ReadOnlyResult::Git(summary, _) => (&summary.task_id, summary.run.get()),
            ReadOnlyResult::Workspace { task, run, .. } => (task, *run),
        };
        let fresh = self.checked_summary(task, run)?;
        ensure!(
            serde_json::to_value(previous)? == serde_json::to_value(fresh)?,
            ReviewIssue::ReadAgain
        );
        Ok(())
    }
    pub fn load_summary(&mut self, task: &str, run: u32) -> Result<ReadOnlyResult> {
        self.check()?;
        ensure!(self.summary_only(), "Review unavailable");
        subscribe_for_selection(&mut self.connection.client, &self.project, task, run)?;
        let result = self.checked_summary(task, run)?;
        let ReadOnlyResult::Git(summary, _) = &result else {
            self.recheck_summary(&result)?;
            return Ok(result);
        };
        let checkout = summary.checkout.as_ref().context("Missing checkout")?;
        let copy = Path::new(&checkout.worktree);
        let pin = crate::review::transfer::RegisteredCopy::capture(&self.root, copy)?;
        smol::block_on(crate::review::transfer::verify_checkout(
            &self.root,
            copy,
            &checkout.branch,
            &checkout.head_sha,
        ))?;
        self.recheck_summary(&result)?;
        ensure!(pin.matches(&self.root, copy), ReviewIssue::ReadAgain);
        Ok(result)
    }
    pub fn load(&mut self, task: &str, run: u32) -> Result<ResultView> {
        ensure!(!self.summary_only(), "Read-only summary");
        self.refresh()?;
        ensure!(
            self.runs()?
                .iter()
                .any(|(id, number)| id == task && *number == run),
            "Unknown attempt"
        );
        let summary = self
            .connection
            .client
            .call(wire::Get {
                project_id: self.project.clone(),
                task_id: task.into(),
                run: NonZeroU32::new(run).context("Missing run")?,
            })
            .map_err(review_error)?;
        self.check()?;
        ensure!(
            summary
                .repository_id
                .as_ref()
                .is_none_or(|id| id == &self.repository),
            "Wrong result repository"
        );
        let SnapshotDetails { delta, all, report } =
            read_snapshot(&mut self.connection.client, &summary, || {
                self.endpoint.validate()?;
                ensure!(
                    self.valid.load(Ordering::Acquire) && self.directory.matches(&self.root),
                    "Review access changed"
                );
                Ok(())
            })?;
        Ok(ResultView {
            summary,
            delta,
            all,
            report,
        })
    }
    pub fn can_read_attachment(&self, summary: &wire::Summary, index: usize) -> bool {
        self.summary_only()
            && summary.project_id == self.project
            && snapshot_attachment(self.connection.welcome(), summary, index)
    }

    pub fn snapshot_attachment(&mut self, result: &ReadOnlyResult, index: usize) -> Result<String> {
        let ReadOnlyResult::Git(summary, Some(_)) = result else {
            anyhow::bail!(ReviewIssue::FileUnavailable)
        };
        ensure!(
            self.can_read_attachment(summary, index),
            ReviewIssue::FileUnavailable
        );
        let item = summary
            .attachments
            .get(index)
            .context("Unknown attachment")?;
        let checkout = summary.checkout.as_ref().context("Missing checkout")?;
        let copy = Path::new(&checkout.worktree);
        let pin = crate::review::transfer::RegisteredCopy::capture(&self.root, copy)?;
        self.recheck_summary(result)?;
        smol::block_on(crate::review::transfer::verify_checkout(
            &self.root,
            copy,
            &checkout.branch,
            &checkout.head_sha,
        ))?;
        self.check()?;
        ensure!(pin.matches(&self.root, copy), ReviewIssue::ReadAgain);
        let bytes = self
            .connection
            .client
            .snapshot_file(summary, &item.id)
            .map_err(review_error)?;
        self.recheck_summary(result)?;
        ensure!(pin.matches(&self.root, copy), ReviewIssue::ReadAgain);
        let text = String::from_utf8(bytes).map_err(|_| ReviewIssue::FileUnavailable)?;
        ensure!(!text.contains('\0'), ReviewIssue::FileUnavailable);
        Ok(text)
    }
    pub fn artifact(&mut self, result: &ResultView, index: usize) -> Result<Vec<u8>> {
        ensure!(!self.summary_only(), "Read-only summary");
        let summary = &result.summary;
        let item = summary.attachments.get(index).context("Unknown artifact")?;
        ensure!(summary.project_id == self.project, "Wrong project");
        ensure!(readable(item), ReviewIssue::FileUnavailable);
        let mut data = Vec::new();
        while data.len() < item.size as usize {
            self.check()?;
            let offset = u32::try_from(data.len())?;
            let limit = NonZeroU32::new(65536).context("chunk size")?;
            let chunk = self
                .connection
                .client
                .call(address!(File,summary,artifact_id:item.id.clone(),offset:offset,limit:limit))
                .map_err(|error| match &error {
                    hub_client::Error::Remote(remote)
                        if remote.data.kind == hub_protocol::Kind::Unavailable =>
                    {
                        anyhow::Error::from(ReviewIssue::FileUnavailable)
                    }
                    _ => review_error(error),
                })?;
            ensure!(
                chunk.total == item.size && !chunk.hex.is_empty(),
                ReviewIssue::FileUnavailable
            );
            data.extend(hex::decode(chunk.hex)?);
        }
        self.check()?;
        ensure!(
            data.len() == item.size as usize && hex::encode(Sha256::digest(&data)) == item.sha256,
            ReviewIssue::FileUnavailable
        );
        Ok(data)
    }
    fn current(&mut self, result: &ResultView, action: &str) -> Result<()> {
        ensure!(!self.summary_only(), "Read-only summary");
        let summary = &result.summary;
        ensure!(
            summary.project_id == self.project && result.allows(action),
            "Action not permitted"
        );
        self.refresh()?;
        let current = self
            .connection
            .client
            .call(wire::Get {
                project_id: self.project.clone(),
                task_id: summary.task_id.clone(),
                run: summary.run,
            })
            .map_err(review_error)?;
        ensure!(
            current.attempt.state != hub_protocol::RunState::Unknown
                && current.revision.0 == summary.revision.0
                && current.rules_revision.0 == summary.rules_revision.0
                && saved_summary(&current)? == saved_summary(summary)?
                && current.allowed_actions.iter().any(|name| name == action),
            "Review changed"
        );
        self.check()
    }
    pub fn preview(
        &mut self,
        result: &ResultView,
        comments: Vec<wire::Comment>,
    ) -> Result<Confirmation> {
        ensure!(!self.summary_only(), "Read-only summary");
        ensure!(
            result.delta.state == State::Complete && result.delta.scope == Scope::RunDelta,
            "Incomplete review"
        );
        ensure!(
            !self.endpoint.is_working()
                || super::git_preview::effective_context(self.connection.welcome()),
            super::git_preview::MISSING_POLICY
        );
        ensure!(
            result.summary.mode != "isolated",
            super::git_preview::NO_SOURCE_PROTECTION
        );
        validate_comments(&result.delta.text, &comments)?;
        self.current(result, "review.preview")?;
        let summary = &result.summary;
        let issued = Instant::now();
        let plan = self.connection.client.call(address!(Preview, summary,
            expected_revision: summary.revision, rules_revision: summary.rules_revision, comments: comments
        )).map_err(|error| match &error {
            hub_client::Error::Remote(remote) if remote.data.kind == hub_protocol::Kind::LimitExceeded => ReviewIssue::CommentLimit.into(),
            _ => review_error(error),
        })?;
        self.check()?;
        ensure!(
            !self.endpoint.is_working() || plan.execution.is_some(),
            "Review execution unavailable"
        );
        Ok(Confirmation { plan, issued })
    }
    pub fn write(
        &mut self,
        result: &ResultView,
        confirmation: Option<Confirmation>,
        pending: &mut Option<Pending>,
    ) -> Result<()> {
        ensure!(!self.summary_only(), "Read-only summary");
        ensure!(pending.is_none(), "Check previous operation");
        let rework = confirmation.is_some();
        ensure!(
            !rework
                || !self.endpoint.is_working()
                || super::git_preview::effective_context(self.connection.welcome()),
            super::git_preview::MISSING_POLICY
        );
        ensure!(
            !rework || result.summary.mode != "isolated",
            super::git_preview::NO_SOURCE_PROTECTION
        );
        self.current(
            result,
            if rework {
                "review.preview"
            } else {
                "tasks.accept"
            },
        )?;
        let summary = &result.summary;
        let mut record = Pending::new(summary, rework);
        let operation_id = record.operation;
        let operation = OperationId(operation_id);
        let store = self
            .endpoint
            .is_working()
            .then(|| {
                super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())
            })
            .transpose()?;
        let begin = |pending: &Pending| -> Result<()> {
            use super::journal::{Action, Record};
            if let Some(store) = &store {
                let action = if pending.rework {
                    Action::Rework
                } else {
                    Action::Accept
                };
                store.begin(
                    &Record::new(pending.operation, action, &pending.task, pending.revision)
                        .review(pending.run),
                )?;
            }
            Ok(())
        };
        let response = if let Some(confirmation) = confirmation {
            let plan = confirmation.plan;
            ensure!(
                confirmation.issued.elapsed() < Duration::from_secs(300)
                    && plan.project_id == self.project
                    && plan.task_id == summary.task_id
                    && plan.snapshot_id == summary.snapshot_id
                    && plan.run == summary.run
                    && plan.expected_revision.0 == summary.revision.0
                    && plan.rules_revision.0 == summary.rules_revision.0
                    && plan
                        .allowed_actions
                        .iter()
                        .any(|name| name == "tasks.rework"),
                "Invalid plan"
            );
            let command = address!(Rework,plan,expected_revision:plan.expected_revision,rules_revision:plan.rules_revision,comments:plan.comments,preview_id:plan.preview_id,operation_id:operation);
            record.command = Some(command.clone());
            begin(&record)?;
            *pending = Some(record);
            self.connection.client.call(command)
        } else {
            begin(&record)?;
            *pending = Some(record);
            self.connection.client.call(address!(Accept,summary,expected_revision:summary.revision,rules_revision:summary.rules_revision,operation_id:operation))
        };
        if response.as_ref().is_err_and(super::journal::rejected) {
            if let Some(store) = &store {
                store.finish(operation_id)?;
            }
            *pending = None;
        }
        let receipt = response.map_err(review_error)?;
        ensure!(
            pending
                .as_ref()
                .is_some_and(|record| record.matches(&receipt)),
            "Check receipt"
        );
        if let Some(store) = store {
            store.finish(operation_id)?;
        }
        *pending = None;
        Ok(())
    }
    pub fn reconcile(&mut self, pending: &Pending) -> Result<()> {
        ensure!(!self.summary_only(), "Read-only summary");
        self.refresh()?;
        let receipt = if let Some(mut command) = pending.command.clone() {
            command.project_id = self.project.clone();
            self.connection.client.recover_rework(&command)
        } else {
            ensure!(!pending.rework, "Missing original rework");
            self.connection.client.call(OperationGet {
                project_id: self.project.clone(),
                operation_id: OperationId(pending.operation),
            })
        }
        .map_err(|error| match &error {
            hub_client::Error::Remote(remote)
                if remote.data.kind == hub_protocol::Kind::OutcomeUnknown =>
            {
                anyhow::Error::from(ReviewIssue::UnknownOutcome)
            }
            _ => review_error(error),
        })?;
        ensure!(
            pending.matches(&receipt) && receipt.project_id == self.project,
            "Mismatched receipt"
        );
        self.check()?;
        if self.endpoint.is_working() {
            super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
                .finish(pending.operation)?;
        }
        Ok(())
    }
}
pub fn changed_lines(patch: &str) -> Vec<wire::Comment> {
    let mut lines = Vec::new();
    let mut old = None;
    let mut new = None;
    let mut positions = None;
    for row in patch.split('\n') {
        if row.starts_with("diff --git ") {
            old = None;
            new = None;
            positions = None;
            continue;
        }
        if row.starts_with("@@ ") {
            let mut ranges = row.split_whitespace().skip(1);
            let mut start = |sign| {
                ranges
                    .next()?
                    .strip_prefix(sign)?
                    .split(',')
                    .next()?
                    .parse::<u32>()
                    .ok()
            };
            positions = start('-').zip(start('+'));
            continue;
        }
        let Some((before, after)) = &mut positions else {
            if let Some(path) = row.strip_prefix("--- a/") {
                old = Some(path)
            }
            if let Some(path) = row.strip_prefix("+++ b/") {
                new = Some(path)
            }
            continue;
        };
        let (side, path, number) = match row.as_bytes().first() {
            Some(b'-') => (Side::Old, old, before),
            Some(b'+') => (Side::New, new, after),
            Some(b' ') => {
                *before = before.saturating_add(1);
                *after = after.saturating_add(1);
                continue;
            }
            _ => continue,
        };
        if let (Some(path), Some(line), Some(fragment)) =
            (path, NonZeroU32::new(*number), row.get(1..))
        {
            lines.push(wire::Comment {
                path: path.into(),
                side,
                line,
                fragment: fragment.into(),
                text: String::new(),
            });
        }
        *number = number.saturating_add(1);
    }
    lines
}

fn validate_comments(delta: &str, comments: &[wire::Comment]) -> Result<()> {
    ensure!(
        serde_json::to_vec(comments)?.len() <= 16384,
        ReviewIssue::CommentLimit
    );
    let lines = changed_lines(delta);
    ensure!(
        !lines.is_empty()
            && !comments.is_empty()
            && comments.len() <= 32
            && comments.iter().all(|note| !note.text.trim().is_empty()
                && lines.iter().any(|line| line.path == note.path
                    && line.side == note.side
                    && line.line == note.line
                    && line.fragment == note.fragment)),
        ReviewIssue::InvalidComment
    );
    Ok(())
}

#[cfg(feature = "git-ipc-test")]
use stand::Fixture;
#[cfg(feature = "git-ipc-test")]
pub use stand::Stage;
#[cfg(feature = "git-ipc-test")]
mod stand {
    use super::*;
    use hub_protocol::{
        context::{self, ConfirmMethod, ConfirmPreview, ContextPlan, Origin, Source},
        git,
    };
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Stage {
        Inspect,
        Prepare,
        Test,
        Preview,
        Start,
        Repeat,
    }
    #[derive(Default)]
    pub(super) struct Fixture {
        git: Option<(git::Preview, git::Plan)>,
        ready: Option<git::Outcome>,
        failure: Option<String>,
        launch: Option<(ConfirmPreview, ContextPlan)>,
    }
    fn run_test(root: &Path) -> Result<String> {
        let test = root.join("test.py");
        ensure!(
            test.canonicalize()? == test
                && context::text_hash(&std::fs::read_to_string(&test)?)
                    == "26f0878aa679ce0d115292a97b634b5ea4d38fcc4394932f90b5999d3b53dcca",
            "Unknown test"
        );
        let output = smol::block_on(
            smol::process::Command::new("/usr/bin/python3")
                .args(["-I", "-B", "test.py"])
                .current_dir(root)
                .output(),
        )?;
        if output.status.success() {
            return Ok("price OK".into());
        }
        let error = "AssertionError: expected 42, got 41";
        ensure!(
            String::from_utf8_lossy(&output.stderr).lines().last() == Some(error),
            "Unknown test failure"
        );
        Ok(error.into())
    }
    impl Session {
        pub fn stage(
            &mut self,
            stage: Stage,
            sample: String,
            current: Option<&ResultView>,
            registration: Option<&crate::review::transfer::RegisteredCopy>,
        ) -> Result<(Option<Stage>, String)> {
            self.refresh()?;
            let project_id = self.project.clone();
            let task_id = String::from("2");
            let target = self.root.join(".agent-hub-worktrees/2");
            let card = self
                .connection
                .client
                .view()
                .and_then(|view| {
                    view.tasks
                        .iter()
                        .find(|task| task.task_id == task_id && !task.archived)
                })
                .context("Missing fixture")?
                .clone();
            match stage {
                Stage::Inspect => {
                    ensure!(
                        card.allowed_actions
                            .iter()
                            .any(|action| action == "git.preview"),
                        "Git unavailable"
                    );
                    let rules = self
                        .connection
                        .client
                        .call(context::RulesQuery {
                            project_id: project_id.clone(),
                        })
                        .map_err(failure)?;
                    let query = git::Preview {
                        project_id,
                        task_id,
                        expected_revision: card.revision,
                        rules_revision: rules.rules_revision,
                        branch: "review/task-2".into(),
                    };
                    let plan = self
                        .connection
                        .client
                        .call(query.clone())
                        .map_err(failure)?;
                    ensure!(
                        plan.mode == git::Mode::Isolated
                            && plan.repository_id == self.repository
                            && Path::new(&plan.execution_dir) == target
                            && plan.allowed_actions == ["git.prepare"],
                        "Wrong plan"
                    );
                    let message = format!(
                        "{} · {} · {}",
                        plan.branch, plan.execution_dir, plan.base.cached_sha
                    );
                    self.fixture.git = Some((query, plan));
                    Ok((Some(Stage::Prepare), message))
                }
                Stage::Prepare => {
                    let (query, plan) = self.fixture.git.take().context("Review Git")?;
                    let operation_id = OperationId(Uuid::new_v4());
                    let request = query
                        .confirm(&plan, operation_id.clone())
                        .map_err(|_| anyhow::anyhow!("Invalid Git plan"))?;
                    self.check()?;
                    self.connection.client.call(request).map_err(failure)?;
                    let deadline = Instant::now() + Duration::from_secs(30);
                    loop {
                        self.check()?;
                        let status = self
                            .connection
                            .client
                            .call(git::Status {
                                project_id: project_id.clone(),
                                operation_id: operation_id.clone(),
                            })
                            .map_err(failure)?;
                        if status.state == git::State::Ready
                            && status.task_id == task_id
                            && status.prepared_sha.as_ref() == Some(&plan.base.cached_sha)
                        {
                            self.fixture.ready = Some(status);
                            return Ok((
                                Some(Stage::Test),
                                format!("Ready · {}", target.display()),
                            ));
                        }
                        ensure!(
                            status.state == git::State::Preparing && Instant::now() < deadline,
                            "Preparation failed"
                        );
                        std::thread::sleep(Duration::from_millis(120));
                    }
                }
                Stage::Test => {
                    let output = run_test(&self.root)?;
                    ensure!(output.starts_with("AssertionError"), "Expected failure");
                    self.fixture.failure = Some(output.clone());
                    Ok((
                        Some(Stage::Preview),
                        format!("python3 -I -B test.py\n{output}\nsample.txt\n{sample}"),
                    ))
                }
                Stage::Preview => {
                    let ready = self.fixture.ready.as_ref().context("No preparation")?;
                    let failure_text = self.fixture.failure.clone().context("No test")?;
                    ensure!(
                        card.revision.0 == ready.revision.0
                            && card
                                .allowed_actions
                                .iter()
                                .any(|action| action == "tasks.preview"),
                        "Task changed"
                    );
                    let rules = self
                        .connection
                        .client
                        .call(context::RulesQuery {
                            project_id: project_id.clone(),
                        })
                        .map_err(failure)?;
                    let preview = context::ContextPreview {
                        project_id,
                        task_id,
                        expected_revision: card.revision,
                        rules_revision: rules.rules_revision,
                        action: "start".into(),
                        agent: "fixture".into(),
                        options: hub_protocol::TaskOptions {
                            mode: Some("offline".into()),
                            model: Some("scripted".into()),
                            effort: None,
                        },
                        target: context::Target {
                            repository_id: self.repository.clone(),
                            mode: "isolated".into(),
                            base: "prepared".into(),
                        },
                        sources: vec![
                            Source {
                                sha256: context::text_hash(&sample),
                                text: sample,
                                unsaved: true,
                                origin: Origin::File {
                                    path: "sample.txt".into(),
                                },
                            },
                            Source {
                                sha256: context::text_hash(&failure_text),
                                text: failure_text,
                                unsaved: false,
                                origin: Origin::Command {
                                    command: "python3 -I -B test.py".into(),
                                    exit_code: Some(1),
                                    redacted: true,
                                    truncated: false,
                                    build_system: None,
                                    stack: None,
                                },
                            },
                        ],
                    };
                    let query = ConfirmPreview {
                        preview,
                        confirm_method: ConfirmMethod::Start,
                    };
                    self.check()?;
                    let plan = self
                        .connection
                        .client
                        .call(query.clone())
                        .map_err(failure)?;
                    ensure!(
                        Path::new(&plan.context.target.actual_root) == target
                            && plan.context.target.sha == ready.prepared_sha
                            && plan.context.target.branch.as_deref() == Some("review/task-2")
                            && plan
                                .plan
                                .allowed_actions
                                .iter()
                                .flatten()
                                .any(|name| name == "tasks.start"),
                        "Wrong target"
                    );
                    let message = format!(
                        "{} · {}\n{}",
                        target.display(),
                        ready.prepared_sha.as_deref().unwrap_or_default(),
                        plan.plan.prompt
                    );
                    self.fixture.launch = Some((query, plan));
                    Ok((Some(Stage::Start), message))
                }
                Stage::Start => {
                    let (query, plan) = self.fixture.launch.take().context("Missing plan")?;
                    ensure!(
                        query
                            .preview
                            .sources
                            .first()
                            .is_some_and(|source| source.text == sample)
                            && query.preview.expected_revision.0 == card.revision.0,
                        "Changed context"
                    );
                    let request = query
                        .confirm(&plan, OperationId(Uuid::new_v4()))
                        .map_err(|_| anyhow::anyhow!("Invalid start"))?;
                    self.check()?;
                    let receipt = self.connection.client.call(request).map_err(failure)?;
                    ensure!(
                        receipt.task.task_id == task_id && receipt.active.is_some(),
                        "Missing run"
                    );
                    Ok((None, format!("#2 · {}", receipt.operation_id.0)))
                }
                Stage::Repeat => {
                    let result = current.context("Missing snapshot")?;
                    ensure!(
                        result.summary.task_id == task_id
                            && target.canonicalize()? == target
                            && result.summary.actual_root.as_deref().map(Path::new)
                                == Some(&target)
                            && result
                                .report
                                .checks
                                .iter()
                                .any(|check| check.command.as_deref()
                                    == Some("python3 -I -B test.py")),
                        "Wrong copy"
                    );
                    for (args, value) in [
                        (
                            ["branch", "--show-current"],
                            result.summary.branch.as_deref(),
                        ),
                        (["rev-parse", "HEAD"], result.summary.sha.as_deref()),
                    ] {
                        let output = smol::block_on(
                            smol::process::Command::new("git")
                                .current_dir(&target)
                                .args(args)
                                .output(),
                        )?;
                        ensure!(
                            output.status.success()
                                && Some(String::from_utf8(output.stdout)?.trim()) == value,
                            "Checkout changed"
                        );
                    }
                    self.check()?;
                    ensure!(
                        registration.is_some_and(|copy| copy.matches(&self.root, &target)),
                        "Registration changed"
                    );
                    Ok((None, run_test(&target)?))
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_comments_use_the_attempt_base() -> Result<()> {
        let patch = "diff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n-b\n+c\n";
        let mut comments = changed_lines(patch);
        assert_eq!(comments.len(), 2);
        for comment in &mut comments {
            comment.text = "Please review".into();
        }
        validate_comments(patch, &comments)?;
        comments.reverse();
        comments[1].fragment = "a".into();
        assert!(validate_comments(patch, &comments).is_err());
        Ok(())
    }

    #[test]
    fn comment_limit_is_shared_and_counts_utf8_bytes() -> Result<()> {
        let patch = "diff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n-b\n+c\n";
        let mut comments = changed_lines(patch);
        let [first, second] = comments.as_mut_slice() else {
            anyhow::bail!("two lines expected")
        };
        first.text = "я".repeat(8000);
        second.text = "строка\n\"\\".into();
        let size = serde_json::to_vec(&comments)?.len();
        let padding = 16384usize.checked_sub(size).context("oversized fixture")?;
        comments
            .last_mut()
            .context("missing comment")?
            .text
            .push_str(&"x".repeat(padding));
        assert_eq!(serde_json::to_vec(&comments)?.len(), 16384);
        validate_comments(patch, &comments)?;
        comments
            .last_mut()
            .context("missing comment")?
            .text
            .push('x');
        assert_eq!(
            validate_comments(patch, &comments)
                .err()
                .and_then(|error| error.downcast::<ReviewIssue>().ok()),
            Some(ReviewIssue::CommentLimit)
        );
        Ok(())
    }
    #[test]
    fn unverified_output_has_no_download() {
        let mut item = wire::Artifact {
            id: "test".into(),
            kind: "output_unavailable".into(),
            path: "check.txt".into(),
            size: 9,
            sha256: String::new(),
        };
        assert!(!readable(&item));
        item.kind = "output".into();
        assert!(!readable(&item));
        item.sha256 = "a".repeat(64);
        assert!(readable(&item));
    }
    #[test]
    fn contradictory_rereads_do_not_share_a_fingerprint() -> Result<()> {
        let rows = include_str!("../../../../ferron/tests/fixtures/agent-hub/v1/review.jsonl");
        let answer = |id: &str| -> Result<serde_json::Value> {
            for row in rows.lines() {
                let frame: serde_json::Value = serde_json::from_str(row)?;
                if frame.get("id").and_then(|value| value.as_str()) == Some(id)
                    && let Some(result) = frame.get("result")
                {
                    return Ok(result.clone());
                }
            }
            anyhow::bail!("Missing example")
        };
        let delta: wire::Patch = serde_json::from_value(answer("503")?)?;
        let mut current = ResultView {
            summary: serde_json::from_value(answer("501")?)?,
            all: wire::Patch {
                scope: Scope::AllChanges,
                ..delta.clone()
            },
            delta,
            report: serde_json::from_value(answer("505")?)?,
        };
        let original = current.fingerprint()?;
        for change in 0..5 {
            let mut other = current.clone();
            match change {
                0 => other.summary.actual_root = Some("/other/repo".into()),
                1 => other.summary.started_at = None,
                2 => other.summary.finished_at = None,
                3 => other.summary.attempt.state = hub_protocol::RunState::Failed,
                _ => other.summary.summary.push_str("different"),
            }
            assert_ne!(other.fingerprint()?, original, "change {change}");
        }
        current.summary.project_id = serde_json::from_str(r#""other""#)?;
        current.summary.repository_id = Some("rebound".into());
        current.summary.rules_revision.0 += 1;
        current.summary.revision.0 += 1;
        current.summary.allowed_actions.clear();
        current.summary.history.clear();
        assert_eq!(current.fingerprint()?, original);
        let mut other = current.clone();
        other.delta.text.push_str("different");
        assert_ne!(other.fingerprint()?, original);
        current.report.checks.push(wire::Check {
            command: None,
            passed: false,
            output: "different".into(),
        });
        assert_ne!(current.fingerprint()?, original);
        Ok(())
    }

    #[test]
    fn rejects_old_rework_attempt() -> Result<()> {
        let operation = Uuid::new_v4();
        let pending = Pending {
            operation,
            task: "3".into(),
            run: 1,
            revision: 7,
            command: None,
            rework: true,
        };
        let mut receipt: Receipt = serde_json::from_value(
            serde_json::json!({"project_id":"p1","task":{"task_id":"3","status":"needs_review","revision":"8","title":"Fix","archived":false,"allowed_actions":[]},"active":{"task_id":"3","run":2,"role":"agent","run_token":"new"},"operation_id":operation}),
        )?;
        assert!(pending.matches(&receipt));
        for run in [1, 3, 0] {
            receipt.active.as_mut().context("missing active")?.run = NonZeroU32::new(run);
            assert!(!pending.matches(&receipt));
        }
        receipt.active.as_mut().context("missing active")?.run = NonZeroU32::new(2);
        assert!(
            !Pending {
                run: u32::MAX,
                ..pending.clone()
            }
            .matches(&receipt)
        );
        assert!(
            !Pending {
                revision: u64::MAX,
                ..pending.clone()
            }
            .matches(&receipt)
        );
        receipt.task.revision.0 = 9;
        assert!(!pending.matches(&receipt));
        Ok(())
    }
}
#[test]
fn shared_snapshot_requires_each_capability_and_exact_rights() -> Result<()> {
    use serde_json::json;
    let mut hello = super::git_preview::working_hello();
    hello.capabilities.extend(
        [
            "execution.workspace",
            "execution.shared",
            "review.snapshot.read",
        ]
        .map(String::from),
    );
    assert!(snapshot_supported(&hello, "shared"));
    assert!(!snapshot_supported(&hello, "isolated"));
    for missing in [
        "review.snapshot.read",
        "execution.shared",
        "execution.workspace",
        "review.checkout",
        "git.context",
        "access.session",
        "tasks.read",
        "tasks.write",
        "git.prepare",
        "review",
    ] {
        let mut old = hello.clone();
        old.capabilities.retain(|name| name != missing);
        assert!(!snapshot_supported(&old, "shared"), "{missing}");
        if missing == "review.snapshot.read" {
            assert!(super::connection::summary_review(&old));
        }
    }
    let frames = include_str!("../../../../ferron/tests/fixtures/agent-hub/v1/review.jsonl")
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let answer = |id: &str| {
        frames
            .iter()
            .find(|f| f["id"] == id && f.get("result").is_some())
            .map(|f| f["result"].clone())
            .context("Missing SDK fixture")
    };
    let mut summary = answer("501")?;
    summary["mode"] = json!("shared");
    summary["allowed_actions"] = json!([]);
    let mut files = summary.clone();
    files["files"] =
        json!([{"path":"src/new","old_path":"src/old","binary":false,"status":"renamed"}]);
    files["attachments"] = json!([{"path":"src/old","id":"a".repeat(64),"kind":"old","size":3,"sha256":"e".repeat(64)}]);
    let mut saved: wire::Summary = serde_json::from_value(files)?;
    assert!(!snapshot_attachment(&hello, &saved, 0));
    let mut with_file = hello.clone();
    with_file.capabilities.push("review.snapshot.file".into());
    assert!(snapshot_attachment(&with_file, &saved, 0));
    let mut missing = with_file.clone();
    missing
        .capabilities
        .retain(|name| name != "review.snapshot.read");
    assert!(!snapshot_attachment(&missing, &saved, 0));
    let item = saved.attachments.first_mut().context("fixture")?;
    item.kind = "new".into();
    assert!(!snapshot_attachment(&with_file, &saved, 0));
    saved.attachments.first_mut().context("fixture")?.path = "src/new".into();
    assert!(snapshot_attachment(&with_file, &saved, 0));
    saved.attachments.first_mut().context("fixture")?.kind = "output".into();
    assert!(!snapshot_attachment(&with_file, &saved, 0));
    let delta = answer("503")?;
    let mut all = delta.clone();
    all["scope"] = json!("all_changes");
    all["state"] = summary["all_changes"].clone();
    let actions = ["tasks.read", "tasks.write", "git.prepare", "review"]
        .map(String::from)
        .to_vec();
    for case in [
        "tasks.read",
        "tasks.write",
        "git.prepare",
        "review",
        "snapshot",
        "attempt",
        "scope",
        "files",
        "revoked",
        "ok",
    ] {
        let mut rights = actions.clone();
        rights.retain(|name| name != case);
        let grant = json!({"request_id":"r","state":"granted","actions":rights,"project_id":"p1","binding_id":"b"});
        let view = json!({"project_id":"p1","tasks":[],"active":[],"pending":[],"results":[summary["attempt"]],"queue":[],"cursor":{"epoch":"test","seq":"1"}});
        let mut first = delta.clone();
        let mut second = all.clone();
        match case {
            "files" => first["files"][0]["path"] = json!("replaced.py"),
            "snapshot" => second["snapshot_id"] = json!("a".repeat(64)),
            "attempt" => second["run"] = json!(2),
            "scope" => second["scope"] = json!("run_delta"),
            _ => {}
        }
        let mut input = Vec::new();
        for (index, result) in [
            json!(hello),
            grant,
            view,
            summary.clone(),
            first,
            second,
            answer("505")?,
        ]
        .into_iter()
        .enumerate()
        {
            hub_protocol::write(
                &mut input,
                &json!({"jsonrpc":"2.0","id":(index+1).to_string(),"result":result}),
            )?;
        }
        let mut output = Vec::new();
        let mut client = hub_client::Client::new(input.as_slice(), &mut output);
        client.hello_g08().map_err(failure)?;
        let grant = client.request_session(AccessRequest {
            root: "/project".into(),
            actions: actions.clone(),
            operation_id: OperationId(Uuid::new_v4()),
        });
        if rights != actions {
            assert!(
                !grant.is_ok_and(|reply| exact_grant(&reply, &actions)),
                "{case}"
            );
            drop(client);
            assert!(!String::from_utf8(output)?.contains("results."));
            continue;
        }
        assert!(exact_grant(&grant.map_err(failure)?, &actions));
        let project = ProjectId("p1".into());
        client.subscribe(project.clone()).map_err(failure)?;
        let saved = client
            .call(wire::Get {
                project_id: project,
                task_id: "3".into(),
                run: NonZeroU32::MIN,
            })
            .map_err(failure)?;
        let checkpoint = std::cell::Cell::new(0);
        let details = read_snapshot(&mut client, &saved, || {
            checkpoint.set(checkpoint.get() + 1);
            ensure!(case != "revoked" || checkpoint.get() < 2, "Access revoked");
            Ok(())
        });
        assert_eq!(details.is_ok(), case == "ok", "{case}: {:?}", details.err());
        drop(client);
        let calls = String::from_utf8(output)?;
        assert_eq!(
            calls.matches("results.diff").count(),
            if matches!(case, "revoked" | "files") {
                1
            } else {
                2
            }
        );
        assert_eq!(
            calls.matches("results.checks").count(),
            usize::from(case == "ok")
        );
        assert!(!calls.contains("review.accept") && !calls.contains("review.rework"));
    }
    Ok(())
}
