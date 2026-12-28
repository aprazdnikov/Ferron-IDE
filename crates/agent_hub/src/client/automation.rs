use super::ssh::Location as Directory;
use super::{
    connection::{Connection, Endpoint},
    git_preview::failure,
    review::grant,
};
use anyhow::{Context, Result, ensure};
pub use hub_protocol::g08::*;
use hub_protocol::{Kind, OperationId, ProjectId, Welcome};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Read,
    Manage,
    Publish,
}
impl Scope {
    fn actions(self) -> Vec<String> {
        let mut actions = vec!["tasks.read"];
        if self == Self::Manage {
            actions.push("tasks.write");
        }
        actions.push("automation.read");
        if self == Self::Publish {
            actions.push("automation.publish");
        }
        actions.into_iter().map(str::to_owned).collect()
    }
    fn supported(self, welcome: &Welcome) -> bool {
        welcome.version == "1.9"
            && self
                .actions()
                .iter()
                .all(|cap| welcome.capabilities.contains(cap))
    }
    pub fn discover(endpoint: &Endpoint) -> Result<Vec<Self>> {
        let connection = endpoint.automation()?;
        Ok([Self::Read, Self::Manage, Self::Publish]
            .into_iter()
            .filter(|scope| scope.supported(connection.welcome()))
            .collect())
    }
}
fn number(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('0') && value.bytes().all(|byte| byte.is_ascii_digit())
}
pub(super) fn valid_target(job: &Job, root: &Path) -> bool {
    let path = match job.kind.as_str() {
        "merge_request" => "merge_requests",
        "failed_pipeline" => "pipelines",
        _ => return false,
    };
    gitlab_host(&job.host)
        && job.repository.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        })
        && root.to_str() == Some(job.root.as_str())
        && number(&job.event_id)
        && job.url
            == format!(
                "{}/{}/-/{}/{}",
                job.host, job.repository, path, job.event_id
            )
        && job.findings.iter().all(|finding| {
            finding.url.as_ref().is_none_or(|url| {
                url.strip_prefix(&format!("{}#note_", job.url))
                    .is_some_and(number)
            })
        })
}
fn same_job(a: &Job, b: &Job) -> bool {
    a.job_id == b.job_id
        && a.kind == b.kind
        && a.root == b.root
        && a.host == b.host
        && a.repository == b.repository
        && a.event_id == b.event_id
        && a.url == b.url
        && a.version == b.version
        && a.head_sha == b.head_sha
        && a.base_sha == b.base_sha
        && a.start_sha == b.start_sha
        && a.source_branch == b.source_branch
        && a.target_branch == b.target_branch
}
pub fn unchanged(previous: &Job, current: &Job) -> bool {
    current.verified
        && !current.stale
        && serde_json::to_value(previous)
            .is_ok_and(|value| serde_json::to_value(current).is_ok_and(|other| value == other))
}
pub fn permitted(scope: Scope, job: &Job, method: &str) -> bool {
    if !job.verified
        || job.stale
        || !matches!(job.policy.as_str(), "manual" | "automatic" | "local")
        || !ci_status(&job.status)
        || !job.allowed_actions.iter().any(|name| name == method)
    {
        return false;
    }
    match method {
        "automation.publish" => {
            scope == Scope::Publish
                && job.kind == "merge_request"
                && matches!(job.status.as_str(), "review" | "failed")
                && matches!(job.policy.as_str(), "manual" | "automatic")
                && job.author.as_deref().is_some_and(number)
                && !job
                    .findings
                    .iter()
                    .any(|f| matches!(f.state.as_str(), "pending" | "uncertain"))
        }
        "automation.stop" => {
            scope == Scope::Manage
                && matches!(job.status.as_str(), "pending" | "queued" | "running")
        }
        "automation.create_task" => scope == Scope::Manage && job.kind == "failed_pipeline",
        _ => false,
    }
}

#[derive(Clone)]
pub enum Choice {
    Publish(Vec<Edit>),
    Stop,
    Draft,
}
impl Choice {
    pub fn method(&self) -> &'static str {
        match self {
            Self::Publish(_) => "automation.publish",
            Self::Stop => "automation.stop",
            Self::Draft => "automation.create_task",
        }
    }
}
#[derive(Clone)]
pub struct Proposal {
    job: Job,
    choice: Choice,
    operation: OperationId,
    accepted: Option<Arc<Receipt>>,
}
impl Proposal {
    pub fn new(scope: Scope, job: &Job, choice: Choice) -> Result<Self> {
        ensure!(permitted(scope, job, choice.method()), "Action unavailable");
        if let Choice::Publish(edits) = &choice {
            let mut selected = std::collections::BTreeSet::new();
            ensure!(
                !edits.is_empty()
                    && edits.iter().all(|edit| selected.insert(edit.index)
                        && !edit.body.trim().is_empty()
                        && edit.body.len() <= 16384
                        && job
                            .findings
                            .get(edit.index)
                            .is_some_and(|finding| finding.index == edit.index
                                && matches!(finding.state.as_str(), "available" | "failed")
                                && finding.position == edit.position
                                && finding.url.is_none())),
                "Invalid selection"
            );
        }
        Ok(Self {
            job: job.clone(),
            choice,
            operation: OperationId(uuid::Uuid::new_v4()),
            accepted: None,
        })
    }
    pub fn choice(&self) -> &Choice {
        &self.choice
    }
    fn check(&self, current: &Job) -> Result<()> {
        ensure!(unchanged(&self.job, current), "Changed review");
        Ok(())
    }
    fn confirmed_publication(&self, job: &Job) -> bool {
        self.accepted.as_ref().is_some_and(|receipt| {
            self.validate_delivery(job, receipt).is_ok() && self.resolved(job)
        })
    }
    fn resolved(&self, job: &Job) -> bool {
        let Choice::Publish(edits) = &self.choice else {
            return false;
        };
        let remaining = job.status == "review"
            && permitted(Scope::Publish, job, "automation.publish")
            && edits.iter().any(|edit| {
                job.findings
                    .get(edit.index)
                    .is_some_and(|item| item.state == "published" && item.url.is_some())
            });
        same_job(&self.job, job)
            && job.verified
            && !job.stale
            && job.author == self.job.author
            && job.policy == self.job.policy
            && job.revision.0 > self.job.revision.0
            && matches!(
                job.status.as_str(),
                "review" | "done" | "failed" | "cancelled"
            )
            && edits.iter().all(|edit| {
                job.findings.get(edit.index).is_some_and(|item| {
                    item.index == edit.index
                        && item.position == edit.position
                        && item.body == edit.body
                        && (matches!(item.state.as_str(), "published" | "failed")
                            || remaining && item.state == "available" && item.url.is_none())
                })
            })
    }
    fn check_draft(&self, receipt: &Receipt) -> Result<()> {
        ensure!(
            match (&self.choice, &receipt.draft) {
                (Choice::Draft, Some(draft)) =>
                    draft.source == self.job.url && draft.sha == self.job.head_sha,
                (Choice::Stop | Choice::Publish(_), None) => true,
                _ => false,
            },
            "Draft changed"
        );
        Ok(())
    }
    fn accept_management(&mut self, receipt: &Receipt) -> Result<()> {
        ensure!(
            self.operation == receipt.operation_id && receipt.action == self.choice.method(),
            "Wrong receipt"
        );
        self.check_draft(receipt)?;
        self.accepted = Some(Arc::new(receipt.clone()));
        Ok(())
    }
    fn validate_delivery(&self, job: &Job, receipt: &Receipt) -> Result<()> {
        ensure!(
            same_job(&self.job, job)
                && job.verified
                && !job.stale
                && job.policy == self.job.policy
                && job.author == self.job.author
                && receipt.operation_id == self.operation
                && receipt.job_id == job.job_id
                && receipt.version == job.version
                && receipt.action == self.choice.method(),
            "Changed receipt target"
        );
        self.check_draft(receipt)
    }
    fn send(
        &self,
        connection: &mut Connection,
        project_id: ProjectId,
    ) -> Result<Receipt, hub_client::Error> {
        let job_id = self.job.job_id.clone();
        let operation_id = self.operation.clone();
        let version = self.job.version.clone();
        let expected_revision = self.job.revision;
        match &self.choice {
            Choice::Stop => connection.client.call(Stop {
                project_id,
                job_id,
                operation_id,
                version,
                expected_revision,
            }),
            Choice::Draft => connection.client.call(CreateTask {
                project_id,
                job_id,
                operation_id,
                version,
                expected_revision,
            }),
            Choice::Publish(findings) => connection.client.call(Publish {
                project_id,
                job_id,
                operation_id,
                version,
                expected_revision,
                author: self.job.author.clone().unwrap_or_default(),
                findings: findings.clone(),
            }),
        }
    }
}

#[derive(Clone, Default)]
pub struct Receipts(Arc<Mutex<Vec<Outstanding>>>);
struct Outstanding {
    endpoint: Endpoint,
    root: Directory,
    proposal: Proposal,
    scope: Scope,
}
impl Outstanding {
    fn matches(&self, endpoint: &Endpoint, root: &std::path::Path) -> bool {
        self.endpoint.same_profile(endpoint) && self.root.matches(root)
    }
}
pub struct Session {
    endpoint: Endpoint,
    connection: Connection,
    root: PathBuf,
    directory: Directory,
    project: ProjectId,
    valid: Arc<AtomicBool>,
    scope: Scope,
    receipts: Receipts,
}
fn submission(
    result: Result<Receipt, hub_client::Error>,
    recovering: bool,
) -> Result<Option<Receipt>> {
    match result {
        Err(hub_client::Error::Remote(error))
            if !recovering
                && matches!(error.data.kind, Kind::StaleRevision | Kind::StaleResult) =>
        {
            Ok(None)
        }
        other => other.map(Some).map_err(failure),
    }
}
impl Session {
    pub fn open(
        endpoint: Endpoint,
        root: PathBuf,
        scope: Scope,
        valid: Arc<AtomicBool>,
        receipts: Receipts,
    ) -> Result<Self> {
        let directory = endpoint.guard(&root)?;
        let mut connection = endpoint.automation()?;
        ensure!(scope.supported(connection.welcome()), "Unsupported");
        let (resolved, _) = grant(&mut connection, &root, &directory, &valid, scope.actions())?;
        let project = resolved.project_id;
        connection
            .client
            .subscribe(project.clone())
            .map_err(failure)?;
        Ok(Self {
            endpoint,
            connection,
            root,
            directory,
            project,
            valid,
            scope,
            receipts,
        })
    }
    fn check(&self) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.valid.load(Ordering::Acquire) && self.directory.matches(&self.root),
            "Access changed"
        );
        Ok(())
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    pub fn saved_publications(&self) -> Result<Vec<uuid::Uuid>> {
        self.check()?;
        if self.scope != Scope::Publish {
            return Ok(Vec::new());
        }
        let store =
            super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?;
        Ok(store
            .unfinished()?
            .into_iter()
            .filter(|record| record.action == super::journal::Action::Publish)
            .map(|record| record.id)
            .collect())
    }

    pub fn check_publication(
        &mut self,
        id: uuid::Uuid,
        finish: bool,
    ) -> Result<Option<super::journal::Outcome>> {
        self.check()?;
        ensure!(self.scope == Scope::Publish, "Publication access required");
        let store =
            super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?;
        let record = store
            .unfinished()?
            .into_iter()
            .find(|record| record.id == id && record.action == super::journal::Action::Publish)
            .context("Missing publication")?;
        if finish {
            self.list()?;
            self.check()?;
            store.remove(&record)?;
            return Ok(None);
        }
        ensure!(
            self.connection
                .welcome()
                .capabilities
                .iter()
                .any(|name| name == "automation.receipt"),
            "Receipt unavailable"
        );
        let result = record.gitlab(&mut self.connection, self.project.clone(), &self.root)?;
        self.check()?;
        Ok(Some(result))
    }

    pub fn list(&mut self) -> Result<Vec<Job>> {
        self.check()?;
        let result = self
            .connection
            .client
            .automation_catalog(&List {
                project_id: self.project.clone(),
            })
            .map_err(failure)?;
        ensure!(
            result.jobs.iter().all(|job| valid_target(job, &self.root)),
            "Invalid target"
        );
        Ok(result.jobs)
    }
    pub fn get(&mut self, expected: &Job) -> Result<Job> {
        self.check()?;
        ensure!(
            expected
                .allowed_actions
                .iter()
                .any(|name| name == "automation.get"),
            "Read unavailable"
        );
        let mut job = self
            .connection
            .client
            .call(Get {
                project_id: self.project.clone(),
                job_id: expected.job_id.clone(),
            })
            .map_err(failure)?;
        ensure!(valid_target(&job, &self.root), "Invalid target");
        if expected.project_id != job.project_id
            || !same_job(expected, &job)
            || expected.author.is_some() && expected.author != job.author
            || expected.policy != job.policy
            || expected.revision.0 == job.revision.0
                && serde_json::to_value(&expected.findings)? != serde_json::to_value(&job.findings)?
        {
            job.stale = true;
            job.allowed_actions.clear();
        }
        if let Some((_, proposal)) = self.pending(&job)?
            && proposal.confirmed_publication(&job)
        {
            super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
                .finish(proposal.operation.0)?;
            self.receipts
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("Receipt lock"))?
                .retain(|item| {
                    item.proposal.operation != proposal.operation || !self.matches(item)
                });
        }
        Ok(job)
    }
    fn matches(&self, item: &Outstanding) -> bool {
        item.matches(&self.endpoint, &self.root)
    }
    fn pending(&self, job: &Job) -> Result<Option<(Scope, Proposal)>> {
        let items = self
            .receipts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt lock"))?;
        Ok(items
            .iter()
            .find(|item| self.matches(item) && same_job(&item.proposal.job, job))
            .map(|item| (item.scope, item.proposal.clone())))
    }
    pub fn outstanding(&self, job: &Job) -> Result<Option<(Scope, uuid::Uuid)>> {
        Ok(self
            .pending(job)?
            .map(|(scope, proposal)| (scope, proposal.operation.0)))
    }
    pub fn confirm(&mut self, proposal: Proposal) -> Result<Option<Receipt>> {
        ensure!(proposal.job.project_id == self.project, "Project changed");
        let current = self.get(&proposal.job)?;
        if proposal.check(&current).is_err() {
            return Ok(None);
        }
        ensure!(
            permitted(self.scope, &current, proposal.choice.method()),
            "Action unavailable"
        );
        self.check()?;
        {
            let mut items = self
                .receipts
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("Receipt lock"))?;
            ensure!(
                !items
                    .iter()
                    .any(|item| self.matches(item) && same_job(&item.proposal.job, &proposal.job)),
                "Reconcile first"
            );
            use super::journal::{Action, Record, Store};
            let (action, edits) = match &proposal.choice {
                Choice::Draft => (Action::Draft, &[][..]),
                Choice::Stop => (Action::Stop, &[][..]),
                Choice::Publish(items) => (Action::Publish, items.as_slice()),
            };
            let mut record = Record::new(
                proposal.operation.0,
                action,
                &proposal.job.job_id,
                proposal.job.revision.0,
            );
            record.automation(&proposal.job, edits)?;
            Store::open(&self.endpoint, &self.root, self.connection.welcome())?.begin(&record)?;
            items.push(Outstanding {
                endpoint: self.endpoint.clone(),
                root: self.directory.clone(),
                proposal: proposal.clone(),
                scope: self.scope,
            });
        }
        let receipt = self.submit(proposal, false)?;
        if receipt.is_none() {
            self.check()?;
            self.connection
                .client
                .subscribe(self.project.clone())
                .map_err(failure)?;
        }
        Ok(receipt)
    }
    pub fn recover(&mut self, job: &Job) -> Result<Receipt> {
        let (scope, proposal) = self.pending(job)?.context("No receipt")?;
        ensure!(scope == self.scope, "Wrong scope");
        self.check()?;
        if let Some(receipt) = &proposal.accepted
            && !matches!(proposal.choice(), Choice::Publish(_))
        {
            ensure!(job.project_id == self.project, "Project changed");
            proposal.validate_delivery(job, receipt)?;
            return Ok(receipt.as_ref().clone());
        }
        self.submit(proposal, true)?
            .context("Missing recovery receipt")
    }
    pub fn delivered(&self, job: &Job, receipt: &Receipt) -> Result<()> {
        if receipt.action == "automation.publish" {
            return Ok(());
        }
        ensure!(
            self.valid.load(Ordering::Acquire) && job.project_id == self.project,
            "Access changed"
        );
        let mut items = self
            .receipts
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Receipt lock"))?;
        let index = items
            .iter()
            .position(|item| {
                self.matches(item)
                    && item.scope == self.scope
                    && item.proposal.operation == receipt.operation_id
            })
            .context("No receipt")?;
        let item = items.get(index).context("Missing operation")?;
        item.proposal.validate_delivery(job, receipt)?;
        super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
            .finish(receipt.operation_id.0)?;
        items.remove(index);
        Ok(())
    }
    fn submit(&mut self, proposal: Proposal, recovering: bool) -> Result<Option<Receipt>> {
        let result = proposal.send(&mut self.connection, self.project.clone());
        if let Ok(receipt) = &result {
            proposal.check_draft(receipt)?;
        }
        if let Ok(receipt) = &result {
            // The refresh can lose its channel after a successful write. Keep the
            // validated reply until the current view actually takes delivery.
            let mut items = self
                .receipts
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("Receipt lock"))?;
            let item = items
                .iter_mut()
                .find(|item| self.matches(item) && item.proposal.operation == proposal.operation)
                .context("Missing operation")?;
            if matches!(proposal.choice(), Choice::Publish(_)) {
                item.proposal.accepted = Some(Arc::new(receipt.clone()));
            } else {
                item.proposal.accept_management(receipt)?;
            }
        } else if !recovering && result.as_ref().is_err_and(super::journal::rejected) {
            super::journal::Store::open(&self.endpoint, &self.root, self.connection.welcome())?
                .finish(proposal.operation.0)?;
            self.receipts
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("Receipt lock"))?
                .retain(|item| {
                    item.proposal.operation != proposal.operation || !self.matches(item)
                });
        }
        submission(result, recovering)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example(id: &str) -> Result<Job> {
        fixture(id)
    }
    fn fixture<T: serde::de::DeserializeOwned>(id: &str) -> Result<T> {
        frame(id)
    }
    fn frame<T: serde::de::DeserializeOwned>(id: &str) -> Result<T> {
        for line in
            include_str!("../../../../ferron/tests/fixtures/agent-hub/g08/examples.jsonl").lines()
        {
            let frame: serde_json::Value = serde_json::from_str(line)?;
            if frame.get("id").and_then(|value| value.as_str()) == Some(id)
                && let Some(data) = frame.get("result")
            {
                return Ok(serde_json::from_value(data.clone())?);
            }
        }
        anyhow::bail!("Missing example")
    }
    fn edits(job: &Job) -> Choice {
        Choice::Publish(
            job.findings
                .iter()
                .take(2)
                .map(|finding| Edit {
                    index: finding.index,
                    body: format!("Edited {}", finding.index),
                    position: finding.position.clone(),
                })
                .collect(),
        )
    }

    #[test]
    fn failed_publication_requires_all_selected_bodies_and_positions() -> Result<()> {
        use super::super::journal::{Action, Outcome, Record};
        let mut job = example("2")?;
        let Choice::Publish(selected) = edits(&job) else {
            anyhow::bail!("Expected publication")
        };
        assert_eq!(selected.len(), 2);
        let mut record = Record::new(
            uuid::Uuid::new_v4(),
            Action::Publish,
            &job.job_id,
            job.revision.0,
        );
        record.automation(&job, &selected)?;
        for (item, edit) in job.findings.iter_mut().zip(&selected) {
            item.body = edit.body.clone();
            item.state = "failed".into();
            item.url = None;
        }
        let first = job.findings.first_mut().context("Missing first")?;
        first.state = "published".into();
        first.url = Some(format!("{}#note_1", job.url));
        assert!(matches!(record.delivery(&job)?, Outcome::PublicationFailed));
        let mut changed = job.clone();
        changed.event_id.push('1');
        assert!(record.delivery(&changed).is_err());
        let mut lost = job.clone();
        lost.findings.get_mut(1).context("Missing second")?.state = "uncertain".into();
        assert!(matches!(record.delivery(&lost)?, Outcome::Accepted));
        let mut mismatch = job.clone();
        mismatch
            .findings
            .first_mut()
            .context("Missing first")?
            .position = job
            .findings
            .get(1)
            .context("Missing second")?
            .position
            .clone();
        assert!(matches!(record.delivery(&mismatch)?, Outcome::Accepted));
        job.findings
            .get_mut(1)
            .context("Missing second")?
            .body
            .push('!');
        assert!(matches!(record.delivery(&job)?, Outcome::Accepted));
        Ok(())
    }

    #[test]
    fn publish_unavailable_read_only() -> Result<()> {
        let mut job = example("2")?;
        assert!(valid_target(&job, Path::new("/lab/demo")));
        for scope in [Scope::Read, Scope::Manage] {
            assert!(Proposal::new(scope, &job, edits(&job)).is_err());
        }
        assert!(Proposal::new(Scope::Publish, &job, edits(&job)).is_ok());
        job.policy = "local".into();
        assert!(Proposal::new(Scope::Publish, &job, edits(&job)).is_err());
        let mut uncertain = example("4")?;
        uncertain.allowed_actions.push("automation.publish".into());
        assert!(Proposal::new(Scope::Publish, &uncertain, edits(&uncertain)).is_err());
        Ok(())
    }
    #[test]
    fn same_branch_different_sha() -> Result<()> {
        let original = example("2")?;
        let proposal = Proposal::new(Scope::Publish, &original, edits(&original))?;
        proposal.check(&original)?;
        let mut stale = original.clone();
        stale.stale = true;
        stale.verified = false;
        assert!(!unchanged(&original, &stale));
        assert!(proposal.check(&stale).is_err());
        for field in [
            "head_sha",
            "version",
            "root",
            "host",
            "repository",
            "event_id",
            "url",
            "author",
            "summary",
            "status",
            "policy",
        ] {
            let mut json = serde_json::to_value(&original)?;
            json[field] = "changed".into();
            let changed: Job = serde_json::from_value(json)?;
            assert!(proposal.check(&changed).is_err(), "{field}");
        }
        let mut changed = original.clone();
        let finding = changed.findings.first_mut().context("missing finding")?;
        finding
            .position
            .as_mut()
            .context("missing position")?
            .old_line = Some(2);
        assert!(proposal.check(&changed).is_err());
        let mut changed = original.clone();
        changed
            .findings
            .first_mut()
            .context("missing finding")?
            .body
            .push('!');
        assert!(proposal.check(&changed).is_err());
        changed = original;
        changed.allowed_actions.clear();
        assert!(proposal.check(&changed).is_err());
        Ok(())
    }
    #[test]
    fn identical_job_cannot_confirm_another_publication() -> Result<()> {
        let job = example("2")?;
        let mut proposal = Proposal::new(Scope::Publish, &job, edits(&job))?;
        let mut current = example("4")?;
        current.findings.get_mut(1).context("missing")?.state = "failed".into();
        assert!(proposal.resolved(&current));
        assert!(!proposal.confirmed_publication(&current));
        let receipt: Receipt = fixture("3")?;
        proposal.accepted = Some(Arc::new(receipt.clone()));
        assert!(!proposal.confirmed_publication(&current));
        proposal.operation = receipt.operation_id;
        assert!(proposal.confirmed_publication(&current));
        Ok(())
    }
    #[test]
    fn accepted_publication_waits_for_each_result() -> Result<()> {
        let job = example("2")?;
        let proposal = Proposal::new(Scope::Publish, &job, edits(&job))?;
        let mut partial = example("4")?;
        assert!(!proposal.resolved(&partial));
        partial.findings.get_mut(1).context("missing")?.state = "failed".into();
        assert!(proposal.resolved(&partial));
        partial
            .findings
            .get_mut(1)
            .context("missing")?
            .body
            .push('!');
        assert!(!proposal.resolved(&partial));
        Ok(())
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn pending_publication_stays_with_its_local_owner() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir()?;
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700))?;
        let endpoint = Endpoint::isolated("test", home.path())?;
        let frame: serde_json::Value = serde_json::from_str(
            include_str!("../../../../ferron/tests/fixtures/agent-hub/v1/hello.jsonl")
                .lines()
                .nth(1)
                .context("hello")?,
        )?;
        let mut welcome: hub_protocol::Welcome = serde_json::from_value(frame["result"].clone())?;
        welcome.version = "1.9".into();
        let legacy = endpoint.clone().pin_local(&welcome)?;
        welcome
            .capabilities
            .push(format!("local.profile.{}", "a".repeat(64)));
        let first = endpoint.clone().pin_local(&welcome)?;
        let job = example("2")?;
        let pending = Outstanding {
            endpoint: first.clone(),
            root: first.guard(home.path())?,
            proposal: Proposal::new(Scope::Publish, &job, edits(&job))?,
            scope: Scope::Publish,
        };
        let original = pending.proposal.operation.clone();
        let restored = endpoint.clone().pin_local(&welcome)?;
        welcome.capabilities = vec![format!("local.profile.{}", "b".repeat(64))];
        let second = endpoint.pin_local(&welcome)?;
        assert!(!pending.matches(&second, home.path()));
        assert!(!pending.matches(&legacy, home.path()));
        assert!(pending.matches(&restored, home.path()));
        assert_eq!(pending.proposal.operation, original);
        Ok(())
    }
    #[test]
    fn pending_review_is_scoped_to_job_and_version() -> Result<()> {
        let original = example("2")?;
        assert!(same_job(&original, &example("4")?));
        assert!(!same_job(&original, &example("5")?));
        let mut next = original.clone();
        next.job_id.push('2');
        assert!(!same_job(&original, &next));
        next = original.clone();
        next.version.push('2');
        assert!(!same_job(&original, &next));
        Ok(())
    }
    #[test]
    fn reconciled_first_comment_releases_only_the_unsent_remainder() -> Result<()> {
        let original = example("2")?;
        let initial = Proposal::new(Scope::Publish, &original, edits(&original))?;
        let mut job = example("4")?;
        job.status = "review".into();
        job.allowed_actions.push("automation.publish".into());
        assert!(!initial.resolved(&job));
        job.findings.get_mut(1).context("missing")?.state = "available".into();
        assert!(initial.resolved(&job));
        assert!(Proposal::new(Scope::Publish, &job, edits(&job)).is_err());
        let item = job.findings.get(1).context("missing")?;
        let retry = Proposal::new(
            Scope::Publish,
            &job,
            Choice::Publish(vec![Edit {
                index: item.index,
                position: item.position.clone(),
                body: item.body.clone(),
            }]),
        )?;
        assert_ne!(initial.operation, retry.operation);
        assert!(
            matches!(retry.choice(),Choice::Publish(items) if items.len()==1&&items.first().is_some_and(|edit|edit.index==1&&edit.body=="Edited 1"))
        );
        job.stale = true;
        assert!(!initial.resolved(&job));
        job.stale = false;
        job.allowed_actions.clear();
        assert!(!initial.resolved(&job));
        Ok(())
    }
    #[test]
    fn only_a_definitive_stale_write_returns_to_the_old_review() {
        let remote = |kind| {
            Err(hub_client::Error::Remote(hub_protocol::RpcError {
                code: -1,
                message: "test".into(),
                data: hub_protocol::ErrorData { reason: None, kind },
            }))
        };
        for kind in [Kind::StaleResult, Kind::StaleRevision] {
            assert!(matches!(submission(remote(kind), false), Ok(None)));
            assert!(submission(remote(kind), true).is_err());
        }
        for kind in [Kind::OutcomeUnknown, Kind::AccessDenied, Kind::Unavailable] {
            assert!(submission(remote(kind), false).is_err());
        }
        assert!(submission(Err(hub_client::Error::Protocol(Kind::StaleResult)), false).is_err());
    }
    #[test]
    fn local_policy_allows_management_only() -> Result<()> {
        let mut job = example("5")?;
        job.policy = "local".into();
        job.status = "review".into();
        assert!(permitted(Scope::Manage, &job, "automation.create_task"));
        job.status = "running".into();
        job.allowed_actions.push("automation.stop".into());
        assert!(permitted(Scope::Manage, &job, "automation.stop"));
        assert!(!permitted(Scope::Read, &job, "automation.stop"));
        Ok(())
    }
    #[test]
    fn management_receipt_survives_failed_refresh_without_resubmitting() -> Result<()> {
        for choice in [Choice::Draft, Choice::Stop] {
            let mut job = example("5")?;
            let mut receipt: Receipt = frame("6")?;
            if matches!(choice, Choice::Stop) {
                job.status = "running".into();
                job.allowed_actions.push("automation.stop".into());
                receipt.action = choice.method().into();
                receipt.draft = None;
            }
            let mut proposal = Proposal::new(Scope::Manage, &job, choice)?;
            receipt.operation_id = proposal.operation.clone();
            proposal.accept_management(&receipt)?;
            let pending = proposal.clone();
            drop(proposal);
            let accepted = pending
                .accepted
                .as_ref()
                .context("Lost reply after disconnect")?;
            pending.validate_delivery(&job, accepted)?;
            assert_eq!(
                accepted.draft.is_some(),
                matches!(pending.choice(), Choice::Draft)
            );
            let mut changed = job.clone();
            changed.root.push('2');
            assert!(pending.validate_delivery(&changed, accepted).is_err());
            job.stale = true;
            assert!(pending.validate_delivery(&job, accepted).is_err());
        }
        Ok(())
    }
    #[test]
    fn mixed_catalog_hosts_and_ci_actions() -> Result<()> {
        assert_eq!(
            Scope::Publish.actions(),
            ["tasks.read", "automation.read", "automation.publish"]
        );
        for host in [
            "https://git.example/group",
            "http://localhost",
            "http://[::1]:8080",
            "http://127.0.0.1",
        ] {
            for mut job in [example("2")?, example("5")?] {
                job.url = job.url.replacen(&job.host, host, 1);
                job.host = host.into();
                assert!(valid_target(&job, Path::new("/lab/demo")));
                assert!(!valid_target(&job, Path::new("/other")));
                job.url.push('1');
                assert!(!valid_target(&job, Path::new("/lab/demo")));
            }
        }
        for host in [
            "https://user@git.example",
            "http://git.example",
            "https://git.example/../x",
        ] {
            assert!(!gitlab_host(host));
        }
        let mut job = example("5")?;
        for status in ["running", "skipped", "queued", "cancelled", "publishing"] {
            job.status = status.into();
            assert!(permitted(Scope::Manage, &job, "automation.create_task"));
        }
        job.stale = true;
        assert!(!permitted(Scope::Manage, &job, "automation.create_task"));
        job.stale = false;
        job.allowed_actions.clear();
        assert!(!permitted(Scope::Manage, &job, "automation.create_task"));
        Ok(())
    }

    #[test]
    fn ci_creates_draft_only() -> Result<()> {
        use hub_protocol::Method;
        let job = example("5")?;
        assert!(Proposal::new(Scope::Read, &job, Choice::Draft).is_err());
        let proposal = Proposal::new(Scope::Manage, &job, Choice::Draft)?;
        assert_eq!(proposal.choice().method(), CreateTask::NAME);
        assert_eq!(CreateTask::NAME, "automation.create_task");
        let mut receipt: Receipt = frame("6")?;
        proposal.check_draft(&receipt)?;
        receipt
            .draft
            .as_mut()
            .context("missing draft")?
            .source
            .push('1');
        assert!(proposal.check_draft(&receipt).is_err());
        receipt = frame("6")?;
        receipt.draft.as_mut().context("missing draft")?.sha = "a".repeat(40);
        assert!(proposal.check_draft(&receipt).is_err());
        assert!(Proposal::new(Scope::Publish, &job, edits(&job)).is_err());
        Ok(())
    }
}
