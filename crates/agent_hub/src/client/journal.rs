use super::{connection::Endpoint, review::grant};
use anyhow::{Context, Result, bail, ensure};
use hub_protocol::{OperationGet, OperationId, Receipt, Welcome, g06, g08};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

pub(super) fn rejected(error: &hub_client::Error) -> bool {
    use hub_protocol::Kind;
    matches!(error,hub_client::Error::Remote(remote) if !matches!(remote.data.kind,Kind::Unknown|Kind::OutcomeUnknown|Kind::OperationConflict|Kind::Unavailable))
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Action {
    Accept,
    Rework,
    Create,
    GitCreate,
    Prepare,
    Edit,
    Archive,
    Retry,
    Resume,
    TaskStop,
    Decision,
    Question,
    QueueEnqueue,
    QueueDequeue,
    QueueResume,
    MessagesEnqueue,
    MessagesEdit,
    MessagesMove,
    MessagesRemove,
    MessagesResume,
    Start,
    Prepared,
    Queue,
    Assign,
    Opinion,
    OpinionStart,
    Save,
    Delete,
    TeamStart,
    TeamResume,
    Handoff,
    Repositories,
    TeamStop,
    Approve,
    Answer,
    Publish,
    Stop,
    Draft,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub id: Uuid,
    pub action: Action,
    revision: u64,
    target: String,
    token: Option<String>,
    version: Option<String>,
    selected: Vec<(usize, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_number: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    collection: bool,
    instance: Uuid,
}
fn instance() -> Uuid {
    static INSTANCE: OnceLock<Uuid> = OnceLock::new();
    *INSTANCE.get_or_init(Uuid::new_v4)
}
impl Record {
    pub(super) fn new(id: Uuid, action: Action, target: &str, revision: u64) -> Self {
        Self {
            id,
            action,
            revision,
            target: digest(target),
            token: None,
            version: None,
            selected: Vec::new(),
            run_number: None,
            collection: false,
            instance: instance(),
        }
    }
    pub(super) fn collection(mut self, selected: bool) -> Self {
        self.collection = selected
            && matches!(
                self.action,
                Action::TeamStart | Action::TeamResume | Action::Handoff
            );
        self
    }
    pub(super) fn opinion_start(request: &g06::OpinionStart) -> Self {
        Self::new(
            request.operation_id.0,
            Action::OpinionStart,
            &request.preview.task_id,
            request.preview.expected_revision.0,
        )
        .version(digest(&request.preview.opinion_of))
    }

    pub(super) fn review(mut self, run: u32) -> Self {
        self.run_number = Some(run);
        self
    }
    pub(super) fn version(mut self, value: String) -> Self {
        self.version = Some(value);
        self
    }
    pub(super) fn prepare(request: &hub_protocol::git::Prepare) -> Self {
        Self::new(
            request.operation_id.0,
            Action::Prepare,
            &request.task_id,
            request.expected_revision.0,
        )
        .version(digest(&request.expected_sha))
    }
    pub(super) fn run(mut self, token: &str) -> Self {
        self.token = Some(digest(token));
        self
    }
    pub(super) fn automation(&mut self, job: &g08::Job, edits: &[g08::Edit]) -> Result<()> {
        self.version = Some(event(job)?);
        for edit in edits {
            self.selected.push((
                edit.index,
                digest(serde_json::to_vec(&(&edit.body, &edit.position))?),
            ));
        }
        Ok(())
    }
}
fn event(job: &g08::Job) -> Result<String> {
    Ok(digest(serde_json::to_vec(&(
        &job.job_id,
        &job.kind,
        &job.host,
        &job.repository,
        &job.root,
        &job.event_id,
        &job.url,
        &job.version,
        &job.head_sha,
        &job.base_sha,
        &job.start_sha,
        &job.author,
        &job.policy,
    ))?))
}
#[derive(Clone)]
pub struct Store {
    path: PathBuf,
    identity: String,
    verified: bool,
}

#[derive(Debug)]
struct Busy;
impl std::fmt::Display for Busy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Check prior receipt or retry after the journal unlocks")
    }
}
impl std::error::Error for Busy {}
pub(super) fn busy(error: &anyhow::Error) -> bool {
    error.is::<Busy>()
}
fn lock_bounded(file: &File) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(std::fs::TryLockError::WouldBlock) => return Err(Busy.into()),
        }
    }
}

fn check_private(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    ensure!(
        metadata.uid() == rustix::process::geteuid().as_raw() && metadata.mode() & 0o077 == 0,
        "Unsafe receipt permissions"
    );
    #[cfg(windows)]
    hub_client::local::check_private(path)?;
    ensure!(
        !metadata.file_type().is_symlink() && path.is_absolute(),
        "Unsafe receipt path"
    );
    Ok(())
}

fn private_directory(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    ensure!(info.is_dir(), "Unsafe receipt directory");
    #[cfg(windows)]
    hub_client::local::check_private_directory(path)?;
    #[cfg(unix)]
    check_private(path, &info)?;
    Ok(())
}

fn create_private(path: &Path) -> Result<File> {
    let mut options = File::options();
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.write(true).create_new(true).open(path)?;
    check_private(path, &file.metadata()?)?;
    Ok(file)
}

impl Store {
    pub fn open(endpoint: &Endpoint, root: &Path, welcome: &Welcome) -> Result<Self> {
        endpoint.validate()?;
        Self::scoped(endpoint.profile_path(), root, endpoint.is_remote(), welcome)
    }
    pub(super) fn scoped(
        profile: &Path,
        root: &Path,
        remote: bool,
        welcome: &Welcome,
    ) -> Result<Self> {
        let mut scope = Sha256::new();
        for path in [profile, root] {
            let canonical;
            let path = if remote {
                path
            } else {
                canonical = crate::memory::physical_path(path)?;
                canonical.as_path()
            };
            scope.update(path.as_os_str().as_encoded_bytes());
            scope.update([0]);
            if !remote {
                let info = path.metadata()?;
                ensure!(
                    info.is_dir() && path.canonicalize()? == path,
                    "Project changed"
                );
                #[cfg(unix)]
                let (device, inode) = (info.dev(), info.ino());
                #[cfg(windows)]
                let (device, inode) = hub_client::local::identity(path)?;
                scope.update(device.to_be_bytes());
                scope.update(inode.to_be_bytes());
            }
        }
        let announced = if remote {
            ensure!(
                welcome.version == "1.9"
                    && welcome.capabilities.iter().any(|name| name == "remote")
                    && !welcome
                        .capabilities
                        .iter()
                        .any(|name| name.starts_with("local.profile.")),
                "Wrong SSH peer"
            );
            let mut ids = welcome
                .capabilities
                .iter()
                .filter(|value| value.starts_with("remote.profile."));
            let id = ids.next().context("Missing SSH identity")?;
            ensure!(
                ids.next().is_none()
                    && id.strip_prefix("remote.profile.").is_some_and(|value| {
                        value.len() == 64
                            && value
                                .bytes()
                                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                    })
                    && profile.to_str().is_some_and(|key| key.ends_with(id)),
                "SSH profile changed"
            );
            Some(id.as_str())
        } else {
            g08::local_profile(welcome)
        };
        scope.update(announced.unwrap_or("manual"));
        #[cfg(not(target_os = "linux"))]
        let base = hub_client::local::data_dir()?;
        #[cfg(target_os = "linux")]
        let base = std::env::var_os("XDG_STATE_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))
            .context("No state directory")?;
        ensure!(base.is_absolute(), "Invalid state directory");
        Ok(Self {
            path: base.join("ferron-hub-receipts-v1"),
            identity: hex::encode(scope.finalize()),
            verified: announced.is_some(),
        })
    }
    pub(super) fn chat_store(&self, backend: &str) -> Option<Self> {
        self.verified.then(|| Self {
            path: self.path.with_file_name("ferron-hub-chat-v1"),
            identity: digest(format!("{}:{}", self.identity, backend)),
            verified: true,
        })
    }

    fn chat_file(&self, task: &str) -> PathBuf {
        self.path
            .join(format!("{}-{}", self.identity, digest(task)))
    }

    fn chat_bytes(&self, task: &str, session: &str, run: Option<u32>) -> Result<Vec<u8>> {
        ensure!(
            self.verified
                && !task.is_empty()
                && run != Some(0)
                && !session.is_empty()
                && session.len() <= 1024
                && !session.chars().any(char::is_control),
            "Invalid chat identity"
        );
        let proof = digest(serde_json::to_vec(&(&self.identity, task, session, run))?);
        Ok(serde_json::to_vec(&(session, run, proof))?)
    }

    pub(super) fn read_chat(&self, task: &str) -> Result<Option<(String, Option<u32>)>> {
        ensure!(self.verified, "Unverified profile");
        if !self.path.try_exists()? {
            return Ok(None);
        }
        private_directory(&self.path)?;
        let path = self.chat_file(task);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        check_private(&path, &metadata)?;
        ensure!(
            metadata.is_file() && metadata.len() <= 8192,
            "Unsafe chat bookmark"
        );
        let bytes = fs::read(path)?;
        let (session, run, _): (String, Option<u32>, String) = serde_json::from_slice(&bytes)?;
        ensure!(
            self.chat_bytes(task, &session, run)? == bytes,
            "Wrong chat identity"
        );
        Ok(Some((session, run)))
    }

    pub(super) fn save_chat(&self, task: &str, session: &str, run: Option<u32>) -> Result<()> {
        let bytes = self.chat_bytes(task, session, run)?;
        let directory = self.lock()?;
        if let Some((previous, attempt)) = self.read_chat(task)? {
            ensure!(attempt <= run, "Chat attempt changed");
            if previous == session && attempt == run {
                return Ok(());
            }
        }
        let temp = self.path.join(format!(".{}", Uuid::new_v4()));
        let mut file = create_private(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temp, self.chat_file(task))?;
        directory.sync_all()?;
        Ok(())
    }

    fn file(&self, record: &Record) -> PathBuf {
        self.path
            .join(format!("{}-{}.json", self.identity, record.id))
    }
    fn encode(&self, record: &Record) -> Result<Vec<u8>> {
        let data = serde_json::to_vec(record)?;
        let mut hash = Sha256::new();
        hash.update(self.identity.as_bytes());
        hash.update(&data);
        Ok(serde_json::to_vec(&(record, hex::encode(hash.finalize())))?)
    }
    fn read(&self, path: &Path) -> Result<Record> {
        let meta = fs::symlink_metadata(path)?;
        check_private(path, &meta)?;
        ensure!(
            meta.is_file() && meta.len() <= 1024 * 1024,
            "Unsafe journal entry"
        );
        let bytes = fs::read(path)?;
        let (record, _): (Record, String) = serde_json::from_slice(&bytes)?;
        ensure!(
            path == self.file(&record) && self.encode(&record)? == bytes,
            "Damaged journal entry"
        );
        Ok(record)
    }
    pub fn entries(&self) -> Result<Vec<Record>> {
        if !self.path.try_exists()? {
            return Ok(Vec::new());
        }
        private_directory(&self.path)?;
        let mut entries = Vec::new();
        for path in fs::read_dir(&self.path)? {
            let path = path?;
            if path
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&self.identity) && name.ends_with(".json"))
            {
                entries.push(self.read(&path.path())?);
            }
        }
        entries.sort_by_key(|r| r.id);
        Ok(entries)
    }
    pub fn unfinished(&self) -> Result<Vec<Record>> {
        Ok(self
            .entries()?
            .into_iter()
            .filter(|r| r.instance != instance())
            .collect())
    }
    #[cfg(windows)]
    fn lock(&self) -> Result<File> {
        hub_client::local::private_directory(&self.path)?;
        private_directory(&self.path)?;
        let path = self.path.join(".lock");
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        check_private(&path, &fs::symlink_metadata(&path)?)?;
        lock_bounded(&file)?;
        Ok(file)
    }

    #[cfg(unix)]
    fn lock(&self) -> Result<File> {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&self.path)?;
        private_directory(&self.path)?;
        File::open(self.path.parent().context("No state directory")?)?.sync_all()?;
        let directory = File::open(&self.path)?;
        lock_bounded(&directory)?;
        Ok(directory)
    }

    #[cfg(windows)]
    fn insert(&self, record: &Record) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.path)?;
        check_private(file.path(), &file.as_file().metadata()?)?;
        file.write_all(&self.encode(record)?)?;
        file.as_file().sync_all()?;
        // MoveFileEx without REPLACE_EXISTING commits a single name even across a crash.
        let path = self.file(record);
        let installed = file.persist_noclobber(&path).map_err(|error| error.error)?;
        installed.sync_all()?;
        check_private(&path, &installed.metadata()?)
    }

    #[cfg(unix)]
    fn insert(&self, record: &Record) -> Result<()> {
        let temp = self.path.join(format!(".{}", Uuid::new_v4()));
        let mut file = create_private(&temp)?;
        let result = (|| -> Result<()> {
            file.write_all(&self.encode(record)?)?;
            file.sync_all()?;
            // Create without replacing a pending operation, even from a second IDE.
            fs::hard_link(&temp, self.file(record))?;
            #[cfg(unix)]
            File::open(&self.path)?.sync_all()?;

            Ok(())
        })();
        fs::remove_file(temp)?;
        result
    }
    pub fn remove(&self, record: &Record) -> Result<()> {
        private_directory(&self.path)?;
        let path = self.file(record);
        ensure!(self.read(&path)? == *record, "Operation changed");
        fs::remove_file(path)?;
        #[cfg(unix)]
        File::open(&self.path)?.sync_all()?;
        Ok(())
    }
    pub(super) fn pending(&self, id: Uuid) -> Result<Option<Record>> {
        Ok(self.entries()?.into_iter().find(|r| r.id == id))
    }
    pub(super) fn finish(&self, id: Uuid) -> Result<()> {
        if let Some(record) = self.pending(id)? {
            self.remove(&record)?;
        }
        Ok(())
    }
    pub(super) fn begin(&self, record: &Record) -> Result<()> {
        let _directory = self.lock()?;
        ensure!(
            !self.entries()?.iter().any(|old| old.action == record.action
                && old.target == record.target
                && old.version == record.version),
            Busy
        );
        self.insert(record)
    }
}
pub enum Outcome {
    Confirmed,
    Draft(g08::Draft),
    Accepted,
    PublicationFailed,
}

impl Action {
    pub fn method(self) -> &'static str {
        match self {
            Self::Accept => "tasks.accept",
            Self::Rework => "tasks.rework",
            Self::Create => "tasks.create",
            Self::GitCreate => "tasks.create",
            Self::Prepare => "git.prepare",
            Self::Edit => "tasks.edit",
            Self::Archive => "tasks.archive",
            Self::Retry => "tasks.retry",
            Self::Resume => "tasks.resume",
            Self::TaskStop => "tasks.stop",
            Self::Decision => "approvals.respond",
            Self::Question => "questions.respond",
            Self::QueueEnqueue => "queue.enqueue",
            Self::QueueDequeue => "queue.dequeue",
            Self::QueueResume => "queue.resume",
            Self::MessagesEnqueue => "messages.enqueue",
            Self::MessagesEdit => "messages.edit",
            Self::MessagesMove => "messages.move",
            Self::MessagesRemove => "messages.remove",
            Self::MessagesResume => "messages.resume",
            Self::Start | Self::Prepared => "tasks.start",
            Self::Queue => "queue.enqueue",
            Self::Assign => "tasks.assign",
            Self::Opinion => "tasks.second_opinion",
            Self::OpinionStart => "opinion.start",
            Self::Save => "templates.save",
            Self::Delete => "templates.delete",
            Self::TeamStart => "teams.start",
            Self::TeamResume => "teams.resume",
            Self::Handoff => "teams.handoff",
            Self::Repositories => "tasks.set_repositories",
            Self::TeamStop => "tasks.stop",
            Self::Approve => "approvals.respond",
            Self::Answer => "questions.respond",
            Self::Publish => "automation.publish",
            Self::Stop => "automation.stop",
            Self::Draft => "automation.create_task",
        }
    }
    fn actions(self, collection: bool) -> Vec<String> {
        let mut actions = vec!["tasks.read"];
        if !matches!(
            self,
            Self::Publish | Self::Approve | Self::Answer | Self::Question | Self::Decision
        ) {
            actions.push("tasks.write");
        }
        match self {
            Self::Question | Self::Decision | Self::Approve | Self::Answer => {
                actions.push("interactions")
            }
            Self::Accept => actions.push("review"),
            Self::Rework => actions.extend(["git.prepare", "review"]),
            Self::MessagesEdit
            | Self::MessagesMove
            | Self::MessagesEnqueue
            | Self::MessagesResume
            | Self::MessagesRemove => actions.push("messages"),
            Self::GitCreate | Self::Prepare | Self::Prepared | Self::Queue => {
                actions.push("git.prepare")
            }
            Self::Assign | Self::Opinion | Self::OpinionStart => actions.push("handoff"),
            Self::Save | Self::Delete => actions.push("templates"),
            Self::TeamStart | Self::TeamResume | Self::Handoff => {
                actions.extend(["git.prepare", "teams"]);
                if collection {
                    actions.push("repositories");
                }
            }
            Self::Repositories => actions.extend(["git.prepare", "repositories"]),
            Self::Publish => actions.extend(["automation.read", "automation.publish"]),
            Self::Stop | Self::Draft => actions.push("automation.read"),
            _ => {}
        }
        actions.into_iter().map(String::from).collect()
    }
}
impl Record {
    pub(super) fn verify_task(&self, receipt: &Receipt) -> Result<()> {
        use Action::*;
        let task = &receipt.task;
        let active = receipt.active.as_ref();
        ensure!(
            receipt.operation_id.0 == self.id
                && (self.action == Archive || !task.archived)
                && active.is_none_or(|run| run.task_id == task.task_id
                    && self
                        .token
                        .as_ref()
                        .is_none_or(|expected| digest(&run.run_token.0) == *expected)),
            "Wrong operation or run"
        );
        if matches!(self.action, Create | GitCreate) {
            ensure!(
                digest(&task.title) == self.target && task.revision.0 == 1 && active.is_none(),
                "Wrong creation"
            );
            return Ok(());
        }
        if self.action == Opinion {
            ensure!(
                task.opinion_of
                    .as_ref()
                    .is_some_and(|id| digest(id) == self.target)
                    && digest(&task.task_id) != self.target
                    && task.revision.0 == 1
                    && active.is_none()
                    && matches!(task.status, hub_protocol::TaskStatus::Planned),
                "Wrong opinion"
            );
            return Ok(());
        }
        ensure!(self.target == digest(&task.task_id), "Wrong task");
        let revision = task.revision.0;
        ensure!(
            match self.action {
                Accept =>
                    self.revision.checked_add(1) == Some(revision)
                        && active.is_none()
                        && task.status == hub_protocol::TaskStatus::Accepted,
                Rework =>
                    self.revision.checked_add(1) == Some(revision)
                        && active.and_then(|run| run.run).is_some_and(|number| self
                            .run_number
                            .and_then(|old| old.checked_add(1))
                            == Some(number.get())),
                Edit => self.revision.checked_add(1) == Some(revision),
                Archive =>
                    active.is_none()
                        && self.version.as_deref()
                            == Some(if task.archived { "archive" } else { "restore" }),
                QueueEnqueue | QueueDequeue | QueueResume | MessagesEnqueue | MessagesEdit
                | MessagesRemove | MessagesMove | MessagesResume => revision >= self.revision,
                OpinionStart =>
                    revision > self.revision
                        && task.status != hub_protocol::TaskStatus::Unknown
                        && task
                            .opinion_of
                            .as_ref()
                            .is_some_and(|parent| parent != &task.task_id
                                && self.version.as_ref() == Some(&digest(parent)))
                        && active.is_some_and(|run| run.role == "agent"
                            && run.run.is_some_and(|number| number.get() == 1)
                            && !run.run_token.0.is_empty()),
                Start | Retry | Resume => revision > self.revision,
                Prepared => self.revision.checked_add(1) == Some(revision) && active.is_some(),
                Queue | Assign =>
                    self.revision.checked_add(1) == Some(revision) && active.is_none(),
                TeamStart | TeamResume => revision >= self.revision && active.is_some(),
                Handoff | Repositories => revision >= self.revision && active.is_none(),
                TaskStop | TeamStop => revision == self.revision && active.is_none(),
                Decision | Question | Approve | Answer => revision >= self.revision,
                _ => false,
            },
            "Unexpected receipt"
        );
        Ok(())
    }
    pub(super) fn delivery(&self, current: &g08::Job) -> Result<Outcome> {
        ensure!(
            self.action == Action::Publish
                && !self.selected.is_empty()
                && self.version.as_ref() == Some(&event(current)?),
            "Publication changed"
        );
        let mut failed = false;
        for (index, hash) in &self.selected {
            let item = current
                .findings
                .get(*index)
                .context("Finding disappeared")?;
            if item.index != *index
                || digest(serde_json::to_vec(&(&item.body, &item.position))?) != *hash
            {
                return Ok(Outcome::Accepted);
            }
            match item.state.as_str() {
                "published" if item.url.is_some() => {}
                "failed" if item.url.is_none() => failed = true,
                _ => return Ok(Outcome::Accepted),
            }
        }
        Ok(if failed {
            Outcome::PublicationFailed
        } else {
            Outcome::Confirmed
        })
    }
    pub(super) fn gitlab(
        &self,
        connection: &mut super::connection::Connection,
        project: hub_protocol::ProjectId,
        root: &Path,
    ) -> Result<Outcome> {
        use super::git_preview::failure;
        let client = &mut connection.client;
        let catalog = client
            .automation_catalog(&g08::List {
                project_id: project.clone(),
            })
            .map_err(failure)?;
        let job = catalog
            .jobs
            .into_iter()
            .find(|job| digest(&job.job_id) == self.target)
            .context("No matching job")?;
        ensure!(
            job.project_id == project && super::automation::valid_target(&job, root),
            "Wrong source"
        );
        let result = client
            .call(g08::ReceiptQuery {
                project_id: project.clone(),
                job_id: job.job_id.clone(),
                operation_id: OperationId(self.id),
                action: self.action.method().into(),
            })
            .map_err(failure)?;
        ensure!(
            result.version == job.version
                && self
                    .revision
                    .checked_add(u64::from(self.action != Action::Draft))
                    == Some(result.revision.0),
            "Wrong receipt"
        );
        let current = client
            .call(g08::Get {
                project_id: project.clone(),
                job_id: job.job_id,
            })
            .map_err(failure)?;
        ensure!(
            current.project_id == project
                && current.verified
                && !current.stale
                && self.version.as_ref() == Some(&event(&current)?)
                && current.revision.0 >= result.revision.0
                && super::automation::valid_target(&current, root),
            "Job changed"
        );
        match self.action {
            Action::Draft => {
                let draft = result.draft.context("Missing draft")?;
                ensure!(
                    draft.source == current.url && draft.sha == current.head_sha,
                    "Changed draft"
                );
                Ok(Outcome::Draft(draft))
            }
            Action::Stop => Ok(Outcome::Confirmed),
            Action::Publish => self.delivery(&current),
            _ => bail!("Unexpected GitLab receipt"),
        }
    }
}

impl Store {
    pub fn check(
        &self,
        endpoint: &Endpoint,
        root: &Path,
        record: &Record,
        valid: &AtomicBool,
    ) -> Result<Outcome> {
        use super::git_preview::failure;
        ensure!(
            self.verified && self.read(&self.file(record))? == *record,
            "No verified profile"
        );
        let directory = endpoint.guard(root)?;
        let mut connection = endpoint.office(None)?;
        ensure!(
            Self::open(endpoint, root, connection.welcome())?.identity == self.identity,
            "Profile changed"
        );
        let actions = record.action.actions(record.collection);
        let has = |name: &str| {
            connection
                .welcome()
                .capabilities
                .iter()
                .any(|cap| cap == name)
        };
        ensure!(
            actions.iter().all(|cap| has(cap))
                && match record.action {
                    Action::OpinionStart =>
                        super::connection::NativeExecution::from_welcome(connection.welcome())
                            .second_opinion,
                    Action::Save | Action::Delete => has("templates.receipt"),
                    Action::Publish | Action::Stop | Action::Draft => has("automation.receipt"),
                    _ => true,
                },
            "Receipt unavailable"
        );
        let (resolved, _) = grant(&mut connection, root, &directory, valid, actions)?;
        let project_id = resolved.project_id;
        connection
            .client
            .subscribe(project_id.clone())
            .map_err(failure)?;
        let operation_id = OperationId(record.id);
        let outcome = match record.action {
            Action::Prepare => {
                use hub_protocol::git;
                let accepted = connection
                    .client
                    .call(git::Lookup {
                        project_id: project_id.clone(),
                        operation_id: operation_id.clone(),
                    })
                    .map_err(failure)?;
                ensure!(
                    accepted.operation_id == operation_id
                        && accepted.project_id == project_id
                        && digest(&accepted.task.task_id) == record.target
                        && record.revision.checked_add(1) == Some(accepted.task.revision.0),
                    "Wrong Git receipt"
                );
                let status = connection
                    .client
                    .call(git::Status {
                        project_id,
                        operation_id,
                    })
                    .map_err(failure)?;
                ensure!(
                    status.task_id == accepted.task.task_id
                        && status.state == git::State::Ready
                        && status.prepared_sha.as_ref().map(digest) == record.version
                        && status
                            .fetched_sha
                            .as_ref()
                            .is_none_or(|sha| Some(digest(sha)) == record.version)
                        && record.revision.checked_add(2) == Some(status.revision.0),
                    "Unverified Git result"
                );
                Outcome::Confirmed
            }
            Action::Publish | Action::Stop | Action::Draft => {
                record.gitlab(&mut connection, project_id, root)?
            }
            Action::Save | Action::Delete => {
                let change = connection
                    .client
                    .call(g06::TemplateReceipt {
                        project_id,
                        operation_id,
                    })
                    .map_err(failure)?;
                ensure!(
                    change.deleted == (record.action == Action::Delete)
                        && digest(change.template_id) == record.target
                        && record.revision.checked_add(1) == Some(change.revision.0),
                    "Wrong template"
                );
                Outcome::Confirmed
            }
            _ => {
                let receipt = connection
                    .client
                    .call(OperationGet {
                        project_id: project_id.clone(),
                        operation_id,
                    })
                    .map_err(failure)?;
                ensure!(receipt.project_id == project_id, "Wrong project");
                record.verify_task(&receipt)?;
                Outcome::Confirmed
            }
        };
        ensure!(
            valid.load(Ordering::Acquire)
                && directory.matches(root)
                && Self::open(endpoint, root, connection.welcome())?.identity == self.identity,
            "Access changed"
        );
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cold_checks_require_original_peer_profile_and_root() -> Result<()> {
        let home = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let mut welcome: Welcome = serde_json::from_value(
            serde_json::json!({"version":"1.9","app_version":"1.9","capabilities":[],"limits":{"frame_bytes":1048576,"prompt_bytes":16384,"title_bytes":256}}),
        )?;
        let local = |welcome: &Welcome| Store::scoped(home.path(), root.path(), false, welcome);
        assert!(!local(&welcome)?.verified);
        welcome
            .capabilities
            .push(format!("local.profile.{}", digest("one")));
        let original = local(&welcome)?;
        assert!(original.verified);
        welcome.capabilities = vec![format!("local.profile.{}", digest("two"))];
        assert_ne!(original.identity, local(&welcome)?.identity);
        let id = format!("remote.profile.{}", digest("remote"));
        welcome.capabilities = vec!["remote".into(), id.clone()];
        let ssh = |peer: &str, path: &str, welcome: &Welcome| {
            Store::scoped(
                Path::new(&format!("{peer} {id}")),
                Path::new(path),
                true,
                welcome,
            )
        };
        let first = ssh("alice@server:22 key1", "/project", &welcome)?;
        for peer in [
            "bob@server:22 key1",
            "alice@server:22 key2",
            "alice@server:23 key1",
        ] {
            assert_ne!(first.identity, ssh(peer, "/project", &welcome)?.identity);
        }
        assert_ne!(
            first.identity,
            ssh("alice@server:22 key1", "/other", &welcome)?.identity
        );
        welcome
            .capabilities
            .push(format!("remote.profile.{}", digest("other")));
        assert!(ssh("alice@server:22 key1", "/project", &welcome).is_err());
        Ok(())
    }

    #[test]
    fn journal_lock_is_bounded_and_never_replaces_an_existing_uuid() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store {
            path: home.path().join("receipts"),
            identity: digest("one"),
            verified: true,
        };
        let record = Record::new(Uuid::new_v4(), Action::Create, "private", 0);
        let lock = store.lock()?;
        let start = std::time::Instant::now();
        assert!(store.begin(&record).is_err_and(|error| busy(&error)));
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
        drop(lock);
        store.begin(&record)?;
        assert!(store.begin(&record).is_err_and(|error| busy(&error)));
        assert!(store.insert(&record).is_err_and(|error| !busy(&error)));
        assert_eq!(store.entries()?.len(), 1);
        Ok(())
    }

    #[test]
    fn rejected_git_write_unlocks_only_its_original_operation() -> Result<()> {
        use hub_protocol::Kind;
        let home = tempfile::tempdir()?;
        let store = Store {
            path: home.path().join("receipts"),
            identity: digest("one"),
            verified: true,
        };
        for action in [Action::Prepare, Action::GitCreate] {
            let record = Record::new(Uuid::new_v4(), action, "private", 1);
            store.begin(&record)?;
            for kind in [
                Kind::OutcomeUnknown,
                Kind::Unknown,
                Kind::OperationConflict,
                Kind::Unavailable,
                Kind::StaleRules,
            ] {
                let error = hub_client::Error::Remote(hub_protocol::RpcError {
                    code: -1,
                    message: String::new(),
                    data: hub_protocol::ErrorData { reason: None, kind },
                });
                if rejected(&error) {
                    store.finish(record.id)?;
                }
                assert_eq!(
                    store.pending(record.id)?.is_none(),
                    kind == Kind::StaleRules
                );
            }
            assert!(!rejected(&hub_client::Error::Protocol(Kind::StaleRules)));
            assert!(!rejected(&hub_client::Error::Io(
                std::io::ErrorKind::UnexpectedEof.into()
            )));
            store.begin(&Record::new(Uuid::new_v4(), action, "private", 1))?;
        }
        assert_eq!(store.entries()?.len(), 2);
        Ok(())
    }

    #[test]
    fn collection_and_single_team_receipts_request_only_their_own_scope() -> Result<()> {
        use Action::*;
        for action in [TeamStart, TeamResume, Handoff] {
            let single = Record::new(Uuid::new_v4(), action, "1", 2);
            let record = single.clone().collection(true);
            let restored: Record = serde_json::from_slice(&serde_json::to_vec(&record)?)?;
            assert_eq!(
                action.actions(single.collection),
                ["tasks.read", "tasks.write", "git.prepare", "teams"]
            );
            assert_eq!(
                action.actions(restored.collection),
                [
                    "tasks.read",
                    "tasks.write",
                    "git.prepare",
                    "teams",
                    "repositories"
                ]
            );
        }
        for action in [TaskStop, TeamStop] {
            assert_eq!(action.actions(true), ["tasks.read", "tasks.write"]);
        }
        for action in [Approve, Answer, Decision, Question] {
            assert_eq!(action.actions(true), ["tasks.read", "interactions"]);
        }
        assert_eq!(
            Accept.actions(false),
            ["tasks.read", "tasks.write", "review"]
        );
        assert_eq!(
            Rework.actions(false),
            ["tasks.read", "tasks.write", "git.prepare", "review"]
        );
        Ok(())
    }

    #[test]
    fn interrupted_team_checks_original_receipt_not_current_run() -> Result<()> {
        for line in
            include_str!("../../../../ferron/tests/fixtures/agent-hub/g07/examples.jsonl").lines()
        {
            let frame: serde_json::Value = serde_json::from_str(line)?;
            if frame.get("id").and_then(|id| id.as_str()) != Some("8") {
                continue;
            }
            let Some(result) = frame.get("result") else {
                continue;
            };
            let mut receipt: Receipt = serde_json::from_value(result.clone())?;
            let record =
                Record::new(receipt.operation_id.0, Action::TeamStart, "1", 2).collection(true);
            record.verify_task(&receipt)?;
            let stop = Record::new(record.id, Action::TeamStop, "1", 3);
            assert!(stop.verify_task(&receipt).is_err());
            let response = Record::new(record.id, Action::Answer, "1", 3).run("other");
            assert!(response.verify_task(&receipt).is_err());
            receipt.active = None;
            assert!(record.verify_task(&receipt).is_err());
            stop.verify_task(&receipt)?;
            response.verify_task(&receipt)?;
            receipt.task.revision = hub_protocol::Counter(4);
            assert!(stop.verify_task(&receipt).is_err());
            return Ok(());
        }
        bail!("Missing team receipt fixture")
    }

    #[test]
    fn separate_entries_survive_reopen_and_manual_completion_is_exact() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("receipts");
        let store = Store {
            path: path.clone(),
            identity: digest("profile-a"),
            verified: true,
        };
        let operation = Uuid::new_v4();
        let mut first = Record::new(operation, Action::Start, "private target", 7);
        first.instance = Uuid::new_v4();
        let second = Record::new(Uuid::new_v4(), Action::Start, "private other", 2);
        store.begin(&first)?;
        drop(store);
        let reopened = Store {
            path: path.clone(),
            identity: digest("profile-a"),
            verified: true,
        };
        assert_eq!(reopened.unfinished()?, vec![first.clone()]);
        reopened.begin(&second)?;
        assert!(
            reopened
                .begin(&Record::new(
                    Uuid::new_v4(),
                    Action::Start,
                    "private target",
                    7
                ))
                .is_err()
        );
        assert_eq!(reopened.unfinished()?, vec![first.clone()]);
        assert_eq!(reopened.entries()?.len(), 2);
        assert!(reopened.begin(&first).is_err());
        let other = Store {
            identity: digest("profile-b"),
            ..reopened.clone()
        };
        assert!(other.entries()?.is_empty());
        for entry in fs::read_dir(&path)? {
            let bytes = fs::read_to_string(entry?.path())?;
            assert!(!bytes.contains("private") && !bytes.contains("profile-a"));
        }
        reopened.remove(&first)?;
        assert_eq!(reopened.entries()?, vec![second]);
        Ok(())
    }
    #[test]
    fn corrupt_or_redirected_entries_are_not_used() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store {
            path: home.path().join("receipts"),
            identity: digest("one"),
            verified: true,
        };
        let first = Record::new(Uuid::new_v4(), Action::Start, "1", 7);
        store.begin(&first)?;
        let file = store.file(&first);
        fs::write(&file, b"{}")?;
        assert!(store.entries().is_err());
        fs::remove_file(&file)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("/dev/null", file)?;
        #[cfg(windows)]
        fs::create_dir(file)?;
        assert!(store.entries().is_err());
        Ok(())
    }
}

#[test]
fn private_chat_bookmark_is_scoped_and_survives_reopen() -> Result<()> {
    let home = tempfile::tempdir()?;
    let store = Store {
        path: home.path().join("receipts"),
        identity: "first".into(),
        verified: true,
    };
    let chat = store
        .chat_store("first-agent")
        .context("missing verified store")?;
    chat.save_chat("card", "session-a", Some(3))?;
    assert!(
        store
            .chat_store("another-agent")
            .context("store")?
            .read_chat("card")?
            .is_none()
    );
    let reopened = store
        .chat_store("first-agent")
        .context("missing reopened store")?;
    assert_eq!(
        reopened.read_chat("card")?,
        Some(("session-a".into(), Some(3)))
    );
    assert!(reopened.read_chat("other")?.is_none());
    assert!(chat.save_chat("card", "session-b", Some(2)).is_err());
    let mut other = chat.clone();
    other.identity = "other".into();
    assert!(other.read_chat("card")?.is_none());
    fs::copy(chat.chat_file("card"), other.chat_file("card"))?;
    assert!(other.read_chat("card").is_err());
    other.verified = false;
    assert!(other.chat_store("first-agent").is_none());
    Ok(())
}

#[test]
fn opinion_launch_receipt_is_not_creation_or_another_run() -> Result<()> {
    use serde_json::json;
    let id = Uuid::new_v4();
    let command = g06::OpinionStart {
        preview: serde_json::from_value(
            json!({"project_id":"p","task_id":"2","opinion_of":"1","expected_revision":"1","rules_revision":"1"}),
        )?,
        operation_id: OperationId(id),
        preview_id: format!("opinion.preview:{}", Uuid::new_v4()),
    };
    let record = Record::opinion_start(&command);
    assert_eq!(
        record.action.actions(false),
        ["tasks.read", "tasks.write", "handoff"]
    );
    let mut response = json!({"operation_id":id,"project_id":"p",
        "task":{"task_id":"2","opinion_of":"1","title":"review","revision":"2","status":"planned","archived":false,"allowed_actions":[]},
        "active":{"task_id":"2","role":"agent","run_token":"one","run":1}
    });
    let receipt: Receipt = serde_json::from_value(response.clone())?;
    record.verify_task(&receipt)?;
    assert!(
        Record::new(id, Action::Opinion, "1", 1)
            .verify_task(&receipt)
            .is_err()
    );
    for (key, value) in [
        ("run", json!(2)),
        ("task_id", json!("3")),
        ("role", json!("other")),
        ("run_token", json!("")),
    ] {
        let mut changed = response.clone();
        changed["active"][key] = value;
        assert!(
            record
                .verify_task(&serde_json::from_value(changed)?)
                .is_err()
        );
    }
    response["task"]["opinion_of"] = json!("9");
    assert!(
        record
            .verify_task(&serde_json::from_value(response)?)
            .is_err()
    );
    Ok(())
}
