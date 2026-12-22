use hub_client::{Client, Error};
use hub_protocol::{
    AccessState, Bind, Counter, Kind, OperationGet, OperationId, Queue, Queued, Receipt, Resolve,
    Resolved,
    context::{ContextPlan, ContextPreview, EnqueuePreview},
};
use serde::Deserialize;
use std::{
    fs::File,
    io::{BufRead, Write},
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub struct Ticket {
    device: u64,
    inode: u64,
    task: String,
    revision: Counter,
    operation: OperationId,
}

impl Ticket {
    fn check(&self, root: &str) -> Result<(), Kind> {
        let current = std::fs::metadata(root).map_err(|_| Kind::WrongProject)?;
        if std::fs::canonicalize(root).map_err(|_| Kind::WrongProject)?
            != std::path::Path::new(root)
            || !current.is_dir()
            || (self.device, self.inode) != (current.dev(), current.ino())
        {
            return Err(Kind::WrongProject);
        }
        Ok(())
    }

    fn verify(&self, project: &Resolved, receipt: &Receipt) -> Result<(), Kind> {
        if receipt.project_id != project.project_id
            || receipt.task.task_id != self.task
            || receipt.operation_id != self.operation
            || receipt.active.is_some()
            || self.revision.0.checked_add(1) != Some(receipt.task.revision.0)
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}

pub struct Session<R, W> {
    client: Client<R, W>,
    ticket: Ticket,
    project: Resolved,
    // Pin the inode until the last identity check, including the consent interval.
    _directory: File,
}

pub enum Outcome {
    Cancelled,
    Unknown(Ticket),
    Accepted(Receipt, Observation),
}

#[derive(serde::Serialize)]
#[serde(tag = "status", content = "row", rename_all = "snake_case")]
pub enum Observation {
    Queued(Queued),
    Started,
    Removed,
    Refresh,
}

pub fn current(view: &hub_protocol::View, receipt: &Receipt) -> Observation {
    let task = &receipt.task.task_id;
    if view.project_id != receipt.project_id {
        return Observation::Refresh;
    }
    let Some(card) = view.tasks.iter().find(|card| &card.task_id == task) else {
        return Observation::Refresh;
    };
    if card.revision.0 < receipt.task.revision.0 {
        return Observation::Refresh;
    }
    if let Some(row) = view.queue.iter().find(|row| &row.task_id == task) {
        return Observation::Queued(row.clone());
    }
    if view.active.iter().any(|entry| &entry.task_id == task)
        || view.results.iter().any(|entry| &entry.task_id == task)
    {
        return Observation::Started;
    }
    if card.revision.0 > receipt.task.revision.0 && card.status == hub_protocol::TaskStatus::Planned
    {
        return Observation::Removed;
    }
    Observation::Refresh
}

impl<R: BufRead, W: Write> Session<R, W> {
    pub fn connect(
        mut client: Client<R, W>,
        ticket: Ticket,
        bind: Bind,
        repository: &str,
    ) -> Result<Self, Error> {
        let root = bind.root.clone();
        let directory = File::open(&root).map_err(|_| Kind::WrongProject)?;
        let metadata = directory.metadata().map_err(|_| Kind::WrongProject)?;
        if (ticket.device, ticket.inode) != (metadata.dev(), metadata.ino()) {
            return Err(Kind::WrongProject.into());
        }
        let hello = client.hello_confirm()?;
        if hello.version != "1.3"
            || ![
                "context",
                "context.confirm",
                "context.snapshot",
                "context.enqueue",
                "tasks.write",
                "tasks.read",
            ]
            .iter()
            .all(|required| hello.capabilities.iter().any(|name| name == required))
        {
            return Err(Kind::Unsupported.into());
        }
        ticket.check(&root)?;
        let grant = client.call(bind)?;
        if grant.state != AccessState::Granted
            || !["tasks.read", "tasks.write"]
                .iter()
                .all(|right| grant.actions.iter().any(|name| name == right))
        {
            return Err(Kind::AccessDenied.into());
        }
        let project = client.call(Resolve { root: root.clone() })?;
        if !project.confirmed
            || project.actual_root != root
            || Some(&project.project_id) != grant.project_id.as_ref()
            || project.repository_id != repository
        {
            return Err(Kind::WrongProject.into());
        }
        ticket.check(&root)?;
        client.subscribe(project.project_id.clone())?;
        Ok(Self {
            client,
            ticket,
            project,
            _directory: directory,
        })
    }

    pub fn recover(mut self) -> Result<Outcome, Error> {
        self.ticket.check(&self.project.actual_root)?;
        let receipt = self.client.call(OperationGet {
            project_id: self.project.project_id.clone(),
            operation_id: self.ticket.operation.clone(),
        })?;
        self.observe(receipt)
    }

    pub fn review(
        mut self,
        preview: ContextPreview,
        consent: impl FnOnce(&ContextPlan) -> Result<bool, Error>,
    ) -> Result<Outcome, Error> {
        self.ticket.check(&self.project.actual_root)?;
        if preview.task_id != self.ticket.task
            || preview.expected_revision.0 != self.ticket.revision.0
            || preview.project_id != self.project.project_id
            || preview.target.repository_id != self.project.repository_id
            || preview.target.mode != "shared"
            || preview.action != "start"
            || !matches!(preview.sources.as_slice(), [source] if source.kind() == "selection")
        {
            return Err(Kind::WrongProject.into());
        }
        let query = EnqueuePreview::new(preview);
        let sent = Instant::now();
        let plan = self.client.call(query.clone())?;
        let confirmation = plan
            .context
            .confirmation
            .as_ref()
            .ok_or(Kind::StaleResult)?;
        if plan.context.target.actual_root != self.project.actual_root {
            return Err(Kind::WrongProject.into());
        }
        if !consent(&plan)? {
            return Ok(Outcome::Cancelled);
        }
        self.ticket.check(&self.project.actual_root)?;
        if sent.elapsed() >= Duration::from_millis(confirmation.ttl_ms) {
            return Err(Kind::StaleResult.into());
        }
        let command = query.confirm(&plan, self.ticket.operation.clone())?;
        match self.client.call(command) {
            Err(Error::Io(_)) => Ok(Outcome::Unknown(self.ticket)),
            Err(error) => Err(error),
            Ok(receipt) => self.observe(receipt),
        }
    }

    fn observe(mut self, receipt: Receipt) -> Result<Outcome, Error> {
        self.ticket.verify(&self.project, &receipt)?;
        self.ticket.check(&self.project.actual_root)?;
        let state = match self.read_state(&receipt) {
            Ok(state) => state,
            Err(Error::Remote(error))
                if matches!(
                    error.data.kind,
                    Kind::AccessDenied | Kind::Expired | Kind::WrongProject
                ) =>
            {
                return Err(Error::Remote(error));
            }
            Err(Error::Protocol(
                kind @ (Kind::AccessDenied | Kind::Expired | Kind::WrongProject),
            )) => return Err(kind.into()),
            Err(_) => Observation::Refresh,
        };
        self.ticket.check(&self.project.actual_root)?;
        Ok(Outcome::Accepted(receipt, state))
    }

    fn read_state(&mut self, receipt: &Receipt) -> Result<Observation, Error> {
        let rows = self.client.call(Queue {
            project_id: self.project.project_id.clone(),
        })?;
        if let Some(row) = rows
            .queue
            .into_iter()
            .find(|row| row.task_id == self.ticket.task)
        {
            return Ok(Observation::Queued(row));
        }
        self.ticket.check(&self.project.actual_root)?;
        self.client.subscribe(self.project.project_id.clone())?;
        Ok(self
            .client
            .view()
            .map_or(Observation::Refresh, |view| current(view, receipt)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ticket(root: &std::path::Path) -> anyhow::Result<Ticket> {
        let identity = root.metadata()?;
        Ok(Ticket {
            device: identity.dev(),
            inode: identity.ino(),
            task: "6".into(),
            revision: Counter(12),
            operation: OperationId(uuid::Uuid::new_v4()),
        })
    }

    #[test]
    fn replaced_root_and_alias_cannot_restore_an_enqueue() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path().join("repo");
        let original = home.path().join("original");
        std::fs::create_dir(&root)?;
        let ticket = ticket(&root)?;
        let path = root.to_string_lossy();
        assert!(ticket.check(&path).is_ok());
        std::fs::rename(&root, &original)?;
        std::fs::create_dir(&root)?;
        assert_eq!(ticket.check(&path), Err(Kind::WrongProject));
        std::fs::remove_dir(&root)?;
        std::os::unix::fs::symlink(original, &root)?;
        assert_eq!(ticket.check(&path), Err(Kind::WrongProject));
        Ok(())
    }

    #[test]
    fn receipt_is_scoped_to_the_current_grant_and_original_operation() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let ticket = ticket(home.path())?;
        let project: Resolved = serde_json::from_value(json!({
            "project_id":"current","canonical_root":home.path(),"actual_root":home.path(),
            "confirmed":true,"repository_id":"new"
        }))?;
        let mut receipt: Receipt = serde_json::from_value(json!({
            "project_id":"current","operation_id":ticket.operation,
            "task":{"task_id":"6","revision":"13","title":"Selection","status":"planned",
                    "archived":false,"allowed_actions":[]}
        }))?;
        assert!(ticket.verify(&project, &receipt).is_ok());
        receipt.project_id.0 = "previous".into();
        assert_eq!(ticket.verify(&project, &receipt), Err(Kind::StaleResult));
        receipt.project_id = project.project_id.clone();
        receipt.task.revision = Counter(12);
        assert_eq!(ticket.verify(&project, &receipt), Err(Kind::StaleResult));
        receipt.task.revision = Counter(13);
        receipt.operation_id = OperationId(uuid::Uuid::new_v4());
        assert_eq!(ticket.verify(&project, &receipt), Err(Kind::StaleResult));
        Ok(())
    }
}
