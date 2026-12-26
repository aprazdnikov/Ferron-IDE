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

pub struct Session {
    endpoint: Endpoint,
    connection: Connection,
    root: PathBuf,
    directory: Directory,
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
impl ResultView {
    pub fn key(&self) -> (String, u32, String) {
        (
            self.summary.task_id.clone(),
            self.summary.run.get(),
            self.summary.snapshot_id.clone(),
        )
    }
    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        let summary = &self.summary;
        Ok(Sha256::digest(serde_json::to_vec(&(
            &summary.snapshot_id,
            &summary.summary,
            &summary.files,
            &summary.attachments,
            &summary.sha,
            &summary.base,
            &summary.branch,
            &summary.mode,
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
        self.summary.attempt.state != hub_protocol::RunState::Unknown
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
    rework: bool,
}
impl Pending {
    pub fn new(summary: &wire::Summary, rework: bool) -> Self {
        Self {
            operation: Uuid::new_v4(),
            task: summary.task_id.clone(),
            revision: summary.revision.0,
            run: summary.run.get(),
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
                        && active.run.is_some_and(|run| run.get() > self.run)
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
    pub fn prompt(&self) -> &str {
        &self.plan.prompt
    }
}
impl Session {
    pub fn connect(home: &Path, root: &Path, valid: Arc<AtomicBool>) -> Result<Self> {
        ensure!(
            home.is_absolute()
                && home.canonicalize()? == home
                && home.join("A/магазин") == root
                && root.canonicalize()? == root,
            "Wrong fixture"
        );
        let directory = Directory::capture(root)?;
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
        let mut connection = endpoint.connect_review_test()?;
        let client = &mut connection.client;
        let path = root.to_str().context("Invalid root")?.to_owned();
        let actions = [
            "tasks.read",
            "tasks.write",
            "messages",
            "interactions",
            "git.prepare",
            "review",
        ]
        .map(String::from)
        .to_vec();
        ensure!(
            valid.load(Ordering::Acquire) && directory.matches(root),
            "Access revoked"
        );
        let request = client
            .call(AccessRequest {
                root: path.clone(),
                operation_id: OperationId(Uuid::new_v4()),
                actions: actions.clone(),
            })
            .map_err(failure)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let grant = loop {
            ensure!(
                valid.load(Ordering::Acquire)
                    && directory.matches(root)
                    && Instant::now() < deadline,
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
        ensure!(
            grant.state == AccessState::Granted && grant.actions == actions,
            "Access denied"
        );
        let resolved = client
            .call(Resolve { root: path.clone() })
            .map_err(failure)?;
        ensure!(
            resolved.confirmed
                && resolved.canonical_root == path
                && resolved.actual_root == path
                && grant.project_id.as_ref() == Some(&resolved.project_id),
            "Wrong project"
        );
        let mut session = Self {
            endpoint,
            connection,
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
    pub fn load(&mut self, task: &str, run: u32) -> Result<ResultView> {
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
            .map_err(failure)?;
        self.check()?;
        let delta = self
            .connection
            .client
            .call(address!(Diff,summary,scope:Scope::RunDelta))
            .map_err(failure)?;
        self.check()?;
        let all = self
            .connection
            .client
            .call(address!(Diff,summary,scope:Scope::AllChanges))
            .map_err(failure)?;
        ensure!(
            delta.state == summary.run_delta && all.state == summary.all_changes,
            "Changed snapshot"
        );
        self.check()?;
        let report = self
            .connection
            .client
            .call(address!(Checks, summary))
            .map_err(failure)?;
        self.check()?;
        Ok(ResultView {
            summary,
            delta,
            all,
            report,
        })
    }
    pub fn artifact(&mut self, result: &ResultView, index: usize) -> Result<Vec<u8>> {
        let summary = &result.summary;
        let item = summary.attachments.get(index).context("Unknown artifact")?;
        ensure!(
            item.size <= 8 * 1024 * 1024 && summary.project_id == self.project,
            "Unavailable artifact"
        );
        let mut data = Vec::new();
        while data.len() < item.size as usize {
            self.check()?;
            let chunk=self.connection.client.call(address!(File,summary,artifact_id:item.id.clone(),offset:u32::try_from(data.len())?,limit:NonZeroU32::new(65536).context("chunk size")?)).map_err(failure)?;
            ensure!(
                chunk.total == item.size && !chunk.hex.is_empty(),
                "Incomplete artifact"
            );
            data.extend(hex::decode(chunk.hex)?);
        }
        self.check()?;
        ensure!(
            data.len() == item.size as usize && hex::encode(Sha256::digest(&data)) == item.sha256,
            "Invalid artifact"
        );
        Ok(data)
    }
    fn current(&mut self, result: &ResultView, action: &str) -> Result<()> {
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
            .map_err(failure)?;
        ensure!(
            current.revision.0 == summary.revision.0
                && current.rules_revision.0 == summary.rules_revision.0
                && current.snapshot_id == summary.snapshot_id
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
        ensure!(
            result.delta.state == State::Complete && result.delta.scope == Scope::RunDelta,
            "Incomplete review"
        );
        validate_comments(&result.delta.text, &comments)?;
        self.current(result, "review.preview")?;
        let summary = &result.summary;
        let issued = Instant::now();
        let plan=self.connection.client.call(address!(Preview,summary,expected_revision:summary.revision,rules_revision:summary.rules_revision,comments:comments)).map_err(failure)?;
        self.check()?;
        Ok(Confirmation { plan, issued })
    }
    pub fn write(
        &mut self,
        result: &ResultView,
        confirmation: Option<Confirmation>,
        pending: &mut Option<Pending>,
    ) -> Result<()> {
        ensure!(pending.is_none(), "Check previous operation");
        let rework = confirmation.is_some();
        self.current(
            result,
            if rework {
                "review.preview"
            } else {
                "tasks.accept"
            },
        )?;
        let summary = &result.summary;
        let record = Pending::new(summary, rework);
        let operation = OperationId(record.operation);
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
            *pending = Some(record);
            self.connection.client.call(address!(Rework,plan,expected_revision:plan.expected_revision,rules_revision:plan.rules_revision,comments:plan.comments,preview_id:plan.preview_id,operation_id:operation))
        } else {
            *pending = Some(record);
            self.connection.client.call(address!(Accept,summary,expected_revision:summary.revision,rules_revision:summary.rules_revision,operation_id:operation))
        };
        if let Err(hub_client::Error::Remote(error)) = &response
            && !matches!(error.data.kind, hub_protocol::Kind::OutcomeUnknown)
        {
            *pending = None;
        }
        let receipt = response.map_err(failure)?;
        ensure!(
            pending
                .as_ref()
                .is_some_and(|record| record.matches(&receipt)),
            "Check receipt"
        );
        *pending = None;
        Ok(())
    }
    pub fn reconcile(&mut self, pending: &Pending) -> Result<()> {
        self.refresh()?;
        let receipt = self
            .connection
            .client
            .call(OperationGet {
                project_id: self.project.clone(),
                operation_id: OperationId(pending.operation),
            })
            .map_err(failure)?;
        ensure!(pending.matches(&receipt), "Mismatched receipt");
        self.check()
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
    let lines = changed_lines(delta);
    ensure!(
        !lines.is_empty()
            && !comments.is_empty()
            && comments.len() <= 32
            && comments.iter().map(|note| note.text.len()).sum::<usize>() <= 16384
            && comments.iter().all(|note| !note.text.trim().is_empty()
                && lines.iter().any(|line| line.path == note.path
                    && line.side == note.side
                    && line.line == note.line
                    && line.fragment == note.fragment)),
        "Invalid run delta"
    );
    Ok(())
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
}

#[test]
fn rejects_old_rework_attempt() -> Result<()> {
    let operation = Uuid::new_v4();
    let pending = Pending {
        operation,
        task: "3".into(),
        run: 1,
        revision: 7,
        rework: true,
    };
    let mut receipt: Receipt = serde_json::from_value(
        serde_json::json!({"project_id":"p1","task":{"task_id":"3","status":"needs_review","revision":"8","title":"Fix","archived":false,"allowed_actions":[]},"active":{"task_id":"3","run":2,"role":"agent","run_token":"new"},"operation_id":operation}),
    )?;
    assert!(pending.matches(&receipt));
    receipt.active.as_mut().context("missing active")?.run = NonZeroU32::new(1);
    assert!(!pending.matches(&receipt));
    Ok(())
}
