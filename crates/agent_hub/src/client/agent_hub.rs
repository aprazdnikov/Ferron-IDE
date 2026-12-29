use super::connection::{Connection, Endpoint, Launch};
use crate::discovery::Installation;
use crate::{Selection, memory::Directory, policy::Access};
use anyhow::{Context, Result, ensure};
pub use hub_protocol as wire;
use hub_protocol::{
    AccessRequest, AccessState, AccessStatus, Bind, Kind, OperationId, Resolve, Revoke,
};
pub mod tasks;
pub use hub_protocol::{AgentInfo, Decision, Resolved, RunState, View, Welcome};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Disconnected,
    Connecting,
    DesktopRequired,
    Pending,
    Denied,
    Expired,
    Revoked,
    ProjectMismatch,
    Incompatible,
    Ready,
    Stale,
    Failed,
    Forgetting,
    RevokeFailed,
    ProfileChanged,
    TimedOut,
}

#[derive(Clone)]
pub struct NativeCreation {
    pub rules: wire::context::Rules,
    pub agents: Vec<AgentInfo>,
}

#[derive(Clone)]
pub struct Snapshot {
    pub session_id: uuid::Uuid,
    pub writable: bool,
    pub context: bool,
    pub configured_context: bool,
    pub missing_policy: bool,
    pub creation: Option<Arc<NativeCreation>>,
    pub restricted_execution: bool,
    pub native_execution: super::connection::NativeExecution,
    pub configured_git: bool,
    pub confirm_context: bool,
    pub enqueue_context: bool,
    pub messages: bool,
    pub interactions: bool,
    pub generation: u64,
    pub project: Resolved,
    pub view: View,
}

#[derive(Clone)]
pub struct State {
    pub phase: Phase,
    pub request: Option<String>,
    pub requested_actions: Vec<String>,
    pub requests: std::collections::BTreeMap<String, Vec<String>>,
    pub welcome: Option<Arc<Welcome>>,
    pub agents: Option<Arc<[AgentInfo]>>,
    pub snapshot: Option<Arc<Snapshot>>,
}

impl State {
    fn new(phase: Phase) -> Self {
        Self {
            phase,
            request: None,
            requested_actions: Vec::new(),
            requests: Default::default(),
            welcome: None,
            agents: None,
            snapshot: None,
        }
    }
}

pub fn matches_root(reported: &str, requested: &str) -> bool {
    #[cfg(windows)]
    {
        let Ok(current) = crate::memory::physical_path(std::path::Path::new(requested)) else {
            return false;
        };
        crate::memory::physical_path(std::path::Path::new(reported))
            .is_ok_and(|path| path == current)
    }
    #[cfg(not(windows))]
    {
        reported == requested
    }
}

pub fn select(
    profile: &str,
    roots: &[PathBuf],
    chosen: Option<&std::path::Path>,
) -> Result<Selection> {
    let root = match (roots, chosen) {
        ([root], None) => root,
        (_, Some(path)) => roots
            .iter()
            .find(|item| item.as_path() == path)
            .context("Unknown project root")?,
        _ => anyhow::bail!("Select one project root"),
    };
    ensure!(!profile.trim().is_empty(), "Select a Hub profile");
    Directory::capture(root)?;
    Ok(Selection {
        profile: profile.into(),
        machine: "local".into(),
        canonical_root: root.clone(),
    })
}

struct Shared {
    session_id: uuid::Uuid,
    tasks: tasks::Queue,
    state: State,
    binding: Option<(String, hub_protocol::ProjectId)>,
    bound_profile: Option<String>,
    profile_known: bool,
    generation: u64,
}

#[cfg(all(
    feature = "ferron",
    any(
        all(target_os = "linux", target_arch = "x86_64"),
        target_os = "macos",
        all(windows, target_arch = "x86_64")
    )
))]
pub use remote::{ConnectionState, HubSsh};

#[cfg(all(
    feature = "ferron",
    any(
        all(target_os = "linux", target_arch = "x86_64"),
        target_os = "macos",
        all(windows, target_arch = "x86_64")
    )
))]
pub fn ssh_selection(ssh: &HubSsh, canonical_root: PathBuf) -> Selection {
    Selection {
        machine: ssh.machine(),
        #[cfg(windows)]
        profile: format!("{} {}", ssh.fingerprint(), ssh.profile()),
        #[cfg(unix)]
        profile: ssh.fingerprint().to_owned(),
        canonical_root,
    }
}

#[derive(Debug)]
struct ProfileChanged;
impl std::fmt::Display for ProfileChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SSH profile changed")
    }
}
impl std::error::Error for ProfileChanged {}

#[derive(Clone)]
enum Transport {
    Local(Endpoint, Directory),
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    Ssh {
        root: PathBuf,
        profile: Arc<std::sync::OnceLock<String>>,
        command: Arc<dyn Fn() -> Result<std::process::Command> + Send + Sync>,
    },
}

impl Transport {
    fn owner_profile<'a>(&self, welcome: &'a hub_protocol::Welcome) -> Option<&'a str> {
        if self.is_remote() {
            super::ssh::remote_profile(welcome).ok()
        } else {
            wire::g08::local_profile(welcome)
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn current_profile(&self, shared: &Shared) -> bool {
        let endpoint = match self {
            Self::Local(endpoint, _) => endpoint,
            #[cfg(any(target_os = "macos", windows))]
            Self::Ssh { profile, .. } => {
                return !shared.profile_known
                    || profile
                        .get()
                        .is_some_and(|id| shared.bound_profile.as_ref() == Some(id));
            }
        };
        !shared.profile_known
            || hub_client::local::expected_profile(endpoint.profile_path())
                .is_ok_and(|id| shared.bound_profile.as_ref() == Some(&id))
    }
    fn is_remote(&self) -> bool {
        match self {
            Self::Local(..) => false,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Ssh { .. } => true,
        }
    }
    fn is_working(&self) -> bool {
        matches!(self, Self::Local(endpoint,_) if endpoint.is_working())
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Local(endpoint, _) => endpoint.validate(),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Ssh { .. } => Ok(()),
        }
    }

    fn matches(&self, path: &std::path::Path) -> bool {
        match self {
            Self::Local(_, root) => root.matches(path),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Ssh { root, .. } => {
                super::ssh::checked_path(path).is_ok() && root.as_os_str() == path.as_os_str()
            }
        }
    }

    fn connect_mode(
        &self,
        access: &Access,
        selection: &Selection,
        launch: Launch<'_>,
        cancelled: Arc<AtomicBool>,
        write: bool,
    ) -> Result<Connection> {
        match self {
            Self::Local(endpoint, _) => {
                endpoint.connect_mode(access, selection, launch, cancelled, write)
            }
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Ssh {
                profile, command, ..
            } => {
                ensure!(
                    matches!(launch, Launch::AttachOnly)
                        && access.session_permitted(selection)
                        && self.matches(&selection.canonical_root),
                    "SSH access denied"
                );
                let connection = Connection::remote(command()?, cancelled, write)?;
                let announced = super::ssh::remote_profile(connection.welcome())?;
                ensure!(
                    profile.get_or_init(|| announced.to_owned()) == announced,
                    ProfileChanged
                );
                Ok(connection)
            }
        }
    }
}

pub struct Session {
    changes: async_channel::Sender<()>,
    receiver: async_channel::Receiver<()>,
    endpoint: Transport,
    selection: Selection,
    shared: Arc<Mutex<Shared>>,
    cancelled: Arc<AtomicBool>,
    forget: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccessScope {
    Read,
    Write,
    WriteWithMessages,
    WriteWithDecisions,
}

impl Session {
    pub fn new(endpoint: Endpoint, selection: Selection) -> Result<Self> {
        ensure!(selection.machine == "local", "Not a local project");
        let root = Directory::capture(&selection.canonical_root)?;
        Self::with_transport(Transport::Local(endpoint, root), selection)
    }

    #[cfg(all(
        feature = "ferron",
        any(
            all(target_os = "linux", target_arch = "x86_64"),
            target_os = "macos",
            all(windows, target_arch = "x86_64")
        )
    ))]
    pub fn ssh(ssh: HubSsh, selection: Selection) -> Result<Self> {
        ensure!(
            selection == ssh_selection(&ssh, selection.canonical_root.clone()),
            "SSH identity changed"
        );
        Self::with_transport(
            Transport::Ssh {
                root: selection.canonical_root.clone(),
                #[cfg(windows)]
                profile: Arc::new(std::sync::OnceLock::from(ssh.profile().to_owned())),
                #[cfg(unix)]
                profile: Default::default(),
                command: Arc::new(move || ssh.bridge()),
            },
            selection,
        )
    }

    fn with_transport(endpoint: Transport, selection: Selection) -> Result<Self> {
        let (changes, receiver) = async_channel::bounded(1);
        Ok(Self {
            changes,
            receiver,
            endpoint,
            selection,
            shared: Arc::new(Mutex::new(Shared {
                session_id: uuid::Uuid::new_v4(),
                tasks: Default::default(),
                state: State::new(Phase::Disconnected),
                binding: None,
                bound_profile: None,
                profile_known: false,
                generation: 0,
            })),
            cancelled: Arc::default(),
            forget: Arc::default(),
        })
    }
    pub fn changes(&self) -> async_channel::Receiver<()> {
        self.receiver.clone()
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }
    #[cfg(all(
        feature = "ferron",
        any(
            all(target_os = "linux", target_arch = "x86_64"),
            target_os = "macos",
            all(windows, target_arch = "x86_64")
        )
    ))]
    pub fn replace_ssh(&mut self, ssh: HubSsh) -> Result<()> {
        ensure!(
            self.selection == ssh_selection(&ssh, self.selection.canonical_root.clone()),
            "SSH identity changed"
        );
        let Transport::Ssh { command, .. } = &mut self.endpoint else {
            anyhow::bail!("Not an SSH session")
        };
        #[cfg(windows)]
        ensure!(
            ssh.profile()
                == self
                    .selection
                    .profile
                    .split_once(' ')
                    .context("Missing owner")?
                    .1,
            "SSH profile changed"
        );
        *command = Arc::new(move || ssh.bridge());
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub fn remote_access(&self) -> Option<(String, Vec<String>)> {
        None
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub fn remote_access(&self) -> Option<(String, Vec<String>)> {
        let Transport::Ssh { profile, .. } = &self.endpoint else {
            return None;
        };
        let shared = self.shared.lock().ok()?;
        shared.binding.as_ref()?;
        Some((profile.get()?.clone(), shared.tasks.actions()))
    }

    pub fn local_endpoint(&self) -> Result<Endpoint> {
        let endpoint = match &self.endpoint {
            Transport::Local(endpoint, _) => endpoint,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Transport::Ssh { .. } => anyhow::bail!("Expected a local subscription"),
        };
        let shared = self
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Session unavailable"))?;
        ensure!(
            shared.state.phase == Phase::Ready && shared.binding.is_some(),
            "Hub subscription changed"
        );
        let welcome = shared
            .state
            .welcome
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing hello"))?;
        ensure!(
            shared.profile_known
                && shared.bound_profile.as_deref() == wire::g08::local_profile(welcome),
            "Profile changed"
        );
        endpoint.clone().pin_local(welcome)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub fn remote_endpoint(&self) -> Option<Endpoint> {
        None
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub fn remote_endpoint(&self) -> Option<Endpoint> {
        let Transport::Ssh {
            command, profile, ..
        } = &self.endpoint
        else {
            return None;
        };
        let state = self.state();
        if state.phase != Phase::Ready || !self.has_binding() {
            return None;
        }
        let weak = Arc::downgrade(&self.shared);
        let changes = self.changes.clone();
        let cancelled = self.cancelled.clone();
        let notify = Arc::new(move |id: &str, actions: &[String]| {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            if let Some(shared) = weak.upgrade()
                && let Ok(mut shared) = shared.lock()
                && shared.state.phase == Phase::Ready
            {
                if actions.is_empty() {
                    shared.state.requests.remove(id);
                } else {
                    shared.state.requests.insert(id.into(), actions.to_vec());
                }
                if let Err(async_channel::TrySendError::Closed(())) = changes.try_send(()) {
                    return;
                }
            }
        });
        Some(Endpoint::remote(super::ssh::Link {
            selection: self.selection.clone(),
            profile: profile.get()?.clone(),
            command: command.clone(),
            cancelled: self.cancelled.clone(),
            notify,
        }))
    }

    pub fn can_reconnect(&self, selection: &Selection) -> bool {
        self.selection == *selection
            && self.state().phase != Phase::ProfileChanged
            && self.profile_valid()
            && self.endpoint.matches(&selection.canonical_root)
    }

    pub fn profile_valid(&self) -> bool {
        #[cfg(not(target_os = "linux"))]
        if !self
            .shared
            .lock()
            .is_ok_and(|shared| self.endpoint.current_profile(&shared))
        {
            return false;
        }
        self.endpoint.validate().is_ok()
    }

    pub fn state(&self) -> State {
        if !self.profile_valid() {
            return State::new(Phase::ProfileChanged);
        }
        if !self.endpoint.matches(&self.selection.canonical_root) {
            return State::new(Phase::Denied);
        }
        self.shared
            .lock()
            .map(|shared| shared.state.clone())
            .unwrap_or_else(|_| State::new(Phase::Failed))
    }

    pub fn is_current(&self, snapshot: &Snapshot) -> bool {
        self.state()
            .snapshot
            .is_some_and(|active| std::ptr::eq(active.as_ref(), snapshot))
    }

    pub fn disconnect(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Ok(mut shared) = self.shared.lock() {
            shared.generation += 1;
            shared.tasks.cancel();
            shared.state = State::new(Phase::Disconnected);
        }
    }

    pub fn has_binding(&self) -> bool {
        self.shared
            .lock()
            .is_ok_and(|shared| shared.binding.is_some())
    }

    pub fn forget(&mut self, access: Access) {
        let permitted = access.session_permitted(&self.selection)
            && self.endpoint.matches(&self.selection.canonical_root);
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        shared.tasks.forget_start();
        let Some((binding_id, project_id)) = shared.binding.take() else {
            return;
        };
        let live = shared.state.phase == Phase::Ready;
        shared.state = State::new(Phase::Forgetting);
        if permitted && live {
            self.forget.store(true, Ordering::Release);
            return;
        }
        self.cancelled.store(true, Ordering::Release);
        shared.generation += 1;
        if !permitted {
            shared.state = State::new(Phase::RevokeFailed);
            return;
        }
        self.cancelled = Arc::default();
        let worker = self.worker(access, None, shared.generation);
        if thread::Builder::new()
            .name("hub-revoke".into())
            .spawn(move || {
                let result = worker.revoke_disconnected(binding_id, project_id);
                if let Ok(mut shared) = worker.current() {
                    shared.state = State::new(if result.is_ok() {
                        Phase::Revoked
                    } else {
                        Phase::RevokeFailed
                    });
                    drop(shared);
                    worker.notify();
                }
            })
            .is_err()
        {
            shared.state = State::new(Phase::RevokeFailed);
        }
    }

    pub fn connect(&mut self, access: Access) -> Result<()> {
        self.connect_with(access, None)
    }

    pub fn connect_with(
        &mut self,
        access: Access,
        installation: Option<Installation>,
    ) -> Result<()> {
        self.open(access, installation, AccessScope::Read)
    }

    pub fn request_write(&mut self, access: Access) -> Result<()> {
        ensure!(
            !self.has_binding(),
            "Forget the old grant before requesting write access"
        );
        self.open(access, None, AccessScope::Write)
    }

    pub fn request_messages(&mut self, access: Access) -> Result<()> {
        ensure!(
            cfg!(target_os = "linux") || self.endpoint.is_remote(),
            "Messages unavailable"
        );
        ensure!(
            !self.has_binding(),
            "Forget the old grant before requesting message access"
        );
        self.open(access, None, AccessScope::WriteWithMessages)
    }

    pub fn request_interactions(&mut self, access: Access) -> Result<()> {
        ensure!(
            !self.has_binding(),
            "Forget the old grant before requesting decisions"
        );
        self.open(access, None, AccessScope::WriteWithDecisions)
    }

    fn open(
        &mut self,
        access: Access,
        installation: Option<Installation>,
        scope: AccessScope,
    ) -> Result<()> {
        self.disconnect();
        if !access.session_permitted(&self.selection) || !self.can_reconnect(&self.selection) {
            if let Ok(mut shared) = self.shared.lock() {
                shared.binding = None;
                shared.state = State::new(Phase::Denied);
            }
            anyhow::bail!("Project access denied");
        }
        self.cancelled = Arc::default();
        self.forget = Arc::default();
        let mut shared = self
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Session unavailable"))?;
        let write = scope != AccessScope::Read;
        if write || shared.binding.is_none() {
            shared.tasks.set_scope(
                scope,
                cfg!(target_os = "linux")
                    || (self.endpoint.is_remote() && scope == AccessScope::WriteWithMessages),
            );
        }
        // A restored binding still has a new subscriber and must pick up any
        // unacknowledged start left by the disconnected worker.
        shared.session_id = uuid::Uuid::new_v4();
        shared.state = State::new(Phase::Connecting);
        let worker = self.worker(access, installation, shared.generation);
        thread::Builder::new()
            .name("hub-subscription".into())
            .spawn(move || worker.run())?;
        Ok(())
    }

    fn worker(
        &self,
        access: Access,
        installation: Option<Installation>,
        generation: u64,
    ) -> Worker {
        Worker {
            changes: self.changes.clone(),
            installation,
            endpoint: self.endpoint.clone(),
            selection: self.selection.clone(),
            access,
            shared: self.shared.clone(),
            cancelled: self.cancelled.clone(),
            forget: self.forget.clone(),
            generation,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.disconnect()
    }
}

struct Worker {
    changes: async_channel::Sender<()>,
    installation: Option<Installation>,
    endpoint: Transport,
    selection: Selection,
    access: Access,
    shared: Arc<Mutex<Shared>>,
    cancelled: Arc<AtomicBool>,
    forget: Arc<AtomicBool>,
    generation: u64,
}

fn operation() -> OperationId {
    OperationId(uuid::Uuid::new_v4())
}

fn failure(error: hub_client::Error) -> Phase {
    let kind = match error {
        hub_client::Error::Protocol(kind) => kind,
        hub_client::Error::Remote(error) => error.data.kind,
        hub_client::Error::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            return Phase::TimedOut;
        }
        hub_client::Error::Io(_) => return Phase::Stale,
    };
    match kind {
        Kind::AccessDenied | Kind::WrongProject => Phase::Denied,
        Kind::Expired => Phase::Expired,
        Kind::Unsupported | Kind::IncompatibleVersion => Phase::Incompatible,
        _ => Phase::Stale,
    }
}

fn phase(state: AccessState) -> Phase {
    match state {
        AccessState::Pending => Phase::Pending,
        AccessState::DesktopRequired => Phase::DesktopRequired,
        AccessState::Denied => Phase::Denied,
        AccessState::Expired => Phase::Expired,
        AccessState::Revoked => Phase::Revoked,
        AccessState::Granted => Phase::Ready,
        AccessState::Unknown => Phase::Incompatible,
    }
}

type Step<T> = std::result::Result<T, Phase>;

impl tasks::Queue {
    fn set_scope(&mut self, scope: AccessScope, messages_supported: bool) {
        self.write = scope != AccessScope::Read;
        self.messages = messages_supported
            && matches!(
                scope,
                AccessScope::WriteWithMessages | AccessScope::WriteWithDecisions
            );
        self.interactions = scope == AccessScope::WriteWithDecisions;
    }
    fn actions(&self) -> Vec<String> {
        let mut rights = vec!["tasks.read".to_string()];
        if self.write {
            rights.push("tasks.write".into());
        }
        if self.messages {
            rights.push("messages".into());
        }
        if self.interactions {
            rights.push("interactions".into());
        }
        rights
    }
}
impl Worker {
    fn notify(&self) {
        // A pending wakeup already covers the latest snapshot. Never queue project data.
        if let Err(async_channel::TrySendError::Closed(())) = self.changes.try_send(()) {
            self.cancelled.store(true, Ordering::Release);
        }
    }

    fn check(&self) -> Step<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Phase::Disconnected);
        }
        #[cfg(not(target_os = "linux"))]
        if !self.endpoint.current_profile(&*self.current()?) {
            return Err(Phase::ProfileChanged);
        }
        if self.endpoint.validate().is_err() {
            return Err(Phase::ProfileChanged);
        }
        if !self.endpoint.matches(&self.selection.canonical_root) {
            return Err(Phase::Denied);
        }
        Ok(())
    }

    fn current(&self) -> Step<std::sync::MutexGuard<'_, Shared>> {
        let shared = self.shared.lock().map_err(|_| Phase::Failed)?;
        if shared.generation != self.generation || self.cancelled.load(Ordering::Acquire) {
            return Err(Phase::Disconnected);
        }
        Ok(shared)
    }

    fn wait(&self, delay: Duration) -> Step<()> {
        let end = Instant::now() + delay;
        while Instant::now() < end {
            self.check()?;
            thread::sleep(
                Duration::from_millis(25).min(end.saturating_duration_since(Instant::now())),
            );
        }
        Ok(())
    }

    fn run(mut self) {
        let mut failures = 0;
        loop {
            let Err(mut status) = self.subscribe() else {
                return;
            };
            let Ok(mut shared) = self.current() else {
                return;
            };
            if self.forget.load(Ordering::Acquire) && status != Phase::Revoked {
                status = Phase::RevokeFailed
            }
            if status == Phase::Denied && shared.binding.is_some() {
                status = Phase::Revoked
            }
            if !matches!(status, Phase::Stale | Phase::TimedOut) {
                shared.binding = None;
            }
            if shared.state.phase == Phase::Ready {
                failures = 0;
            }
            let retry = failures < 4
                && (status == Phase::Stale
                    || (status == Phase::TimedOut && shared.binding.is_some()));
            if !retry {
                shared.tasks.cancel();
            }
            if status == Phase::Stale && !retry {
                status = Phase::Failed
            }
            let welcome = if matches!(
                status,
                Phase::DesktopRequired | Phase::Incompatible | Phase::Denied | Phase::Expired
            ) {
                shared.state.welcome.take()
            } else {
                None
            };
            shared.state = State::new(if retry { Phase::Stale } else { status });
            shared.state.welcome = welcome;
            if retry {
                shared.generation += 1;
            }
            drop(shared);
            self.notify();
            self.generation += 1;
            if !retry {
                return;
            }
            let delay = Duration::from_millis(250 << failures);
            failures += 1;
            if let Err(status) = self.wait(delay) {
                if let Ok(mut shared) = self.current() {
                    shared.binding = None;
                    shared.state = State::new(status);
                    drop(shared);
                    self.notify();
                }
                return;
            }
        }
    }

    fn revoke_disconnected(
        &self,
        binding_id: String,
        project_id: hub_protocol::ProjectId,
    ) -> Step<()> {
        self.check()?;
        let write = self.current()?.tasks.write;
        let mut connection = self
            .endpoint
            .connect_mode(
                &self.access,
                &self.selection,
                Launch::AttachOnly,
                self.cancelled.clone(),
                write,
            )
            .map_err(|_| Phase::RevokeFailed)?;
        self.check()?;
        if !self.current()?.profile_known
            || self.current()?.bound_profile.as_deref()
                != self.endpoint.owner_profile(connection.welcome())
        {
            return Err(Phase::RevokeFailed);
        }
        let grant = connection
            .client
            .call(Bind {
                root: self
                    .selection
                    .canonical_root
                    .to_str()
                    .ok_or(Phase::Denied)?
                    .to_owned(),
                binding_id: binding_id.clone(),
                operation_id: operation(),
            })
            .map_err(failure)?;
        if grant.state != AccessState::Granted
            || grant.project_id.as_ref() != Some(&project_id)
            || grant.binding_id.as_ref() != Some(&binding_id)
        {
            return Err(Phase::RevokeFailed);
        }
        self.check()?;
        Self::revoke(&mut connection, project_id, binding_id)
    }

    fn revoke(
        connection: &mut Connection,
        project_id: hub_protocol::ProjectId,
        binding_id: String,
    ) -> Step<()> {
        let reply = connection
            .client
            .call(Revoke {
                project_id,
                binding_id,
                operation_id: operation(),
            })
            .map_err(failure)?;
        if reply.state != AccessState::Revoked {
            return Err(Phase::RevokeFailed);
        }
        Ok(())
    }

    fn subscribe(&mut self) -> Step<()> {
        self.check()?;
        let write = self.current()?.tasks.write;
        let installation = self.installation.take();
        let mut connection = self
            .endpoint
            .connect_mode(
                &self.access,
                &self.selection,
                installation
                    .as_ref()
                    .map(Launch::Explicit)
                    .unwrap_or_default(),
                self.cancelled.clone(),
                write,
            )
            .map_err(|error| {
                if error.is::<super::connection::ServiceAbsent>() {
                    Phase::Disconnected
                } else if error.is::<ProfileChanged>() {
                    Phase::ProfileChanged
                } else if error.is::<super::connection::Incompatible>() {
                    Phase::Incompatible
                } else if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::TimedOut)
                {
                    Phase::TimedOut
                } else {
                    Phase::Stale
                }
            })?;
        self.current()?.state.welcome = Some(Arc::new(connection.welcome().clone()));
        self.notify();
        let cards = super::connection::uses_card_creation(connection.welcome());
        if cards {
            let mut shared = self.current()?;
            if shared.tasks.messages && !shared.tasks.interactions {
                return Err(Phase::Incompatible);
            }
            shared.tasks.messages = false;
        }
        let messages = self.current()?.tasks.messages;
        let interactions = self.current()?.tasks.interactions;
        if !connection.supports("events.subscribe")
            || (interactions && !connection.supports("approvals.list"))
            || (messages && !connection.supports("messages.list"))
        {
            return Err(Phase::Incompatible);
        }
        self.check()?;
        let root = self
            .selection
            .canonical_root
            .to_str()
            .ok_or(Phase::Denied)?
            .to_owned();
        let previous = self.current()?.binding.clone();
        let actions = self.current()?.tasks.actions();
        let owner_profile = self
            .endpoint
            .owner_profile(connection.welcome())
            .map(str::to_owned);
        if self.current()?.profile_known && self.current()?.bound_profile != owner_profile {
            return Err(Phase::ProfileChanged);
        }
        let mut grant = if let Some((binding_id, _)) = &previous {
            connection.client.call(Bind {
                root: root.clone(),
                operation_id: operation(),
                binding_id: binding_id.clone(),
            })
        } else {
            connection.client.call(AccessRequest {
                root: root.clone(),
                operation_id: operation(),
                actions: actions.clone(),
            })
        }
        .map_err(failure)?;
        while grant.state == AccessState::Pending {
            {
                let mut shared = self.current()?;
                shared.state.phase = Phase::Pending;
                if self.endpoint.is_remote() && !super::ssh::valid_request(&grant.request_id) {
                    return Err(Phase::Denied);
                }
                shared.state.requested_actions = actions.clone();
                shared.state.request = Some(grant.request_id.clone());
            }
            self.notify();
            self.wait(Duration::from_millis(250))?;
            grant = connection
                .client
                .call(AccessStatus {
                    request_id: grant.request_id,
                })
                .map_err(failure)?;
        }
        if grant.state != AccessState::Granted {
            return Err(phase(grant.state));
        }
        self.check()?;
        let project_id = grant.project_id.ok_or(Phase::Denied)?;
        let binding_id = grant.binding_id.ok_or(Phase::Denied)?;
        if (self.endpoint.is_remote()
            && (grant.actions != actions
                || previous.as_ref().is_some_and(|(id, _)| id != &binding_id)))
            || previous.is_some_and(|(_, old)| old != project_id)
            || (interactions && !grant.actions.iter().any(|action| action == "interactions"))
            || (messages && !grant.actions.iter().any(|action| action == "messages"))
            || (write && !grant.actions.iter().any(|action| action == "tasks.write"))
            || !grant.actions.iter().any(|action| action == "tasks.read")
        {
            return Err(Phase::Denied);
        }
        self.current()?.state.request = None;
        self.current()?.bound_profile = owner_profile;
        self.current()?.profile_known = true;
        self.current()?.binding = Some((binding_id.clone(), project_id.clone()));
        let resolved = connection.client.call(Resolve { root: root.clone() });
        let project = match resolved {
            Ok(project) => project,
            Err(error) => {
                if cards || (!cfg!(target_os = "linux") && !self.endpoint.is_remote()) {
                    Self::revoke(&mut connection, project_id, binding_id)
                        .map_err(|_| Phase::RevokeFailed)?;
                }
                return Err(failure(error));
            }
        };
        let same_root = |reported: &str| {
            if self.endpoint.is_remote() {
                reported == root
            } else {
                matches_root(reported, &root)
            }
        };
        if (cards || !cfg!(target_os = "linux") || self.endpoint.is_remote())
            && (!project.confirmed
                || project.project_id != project_id
                || !same_root(&project.canonical_root)
                || !same_root(&project.actual_root))
        {
            if cards || (!cfg!(target_os = "linux") && !self.endpoint.is_remote()) {
                Self::revoke(&mut connection, project_id, binding_id)
                    .map_err(|_| Phase::RevokeFailed)?;
            }
            return Err(Phase::ProjectMismatch);
        }
        self.check()?;
        if cards || (!cfg!(target_os = "linux") && !self.endpoint.is_remote()) {
            connection
                .client
                .subscribe(project_id.clone())
                .map_err(failure)?;
        }
        let agents: Option<Arc<[AgentInfo]>> = match connection.client.call(hub_protocol::Agents {
            project_id: project_id.clone(),
        }) {
            Ok(reply) if reply.project_id == project_id => Some(Arc::from(reply.agents)),
            Ok(_) => return Err(Phase::Denied),
            Err(hub_client::Error::Remote(error)) if error.data.kind == Kind::Unsupported => None,
            Err(error) => return Err(failure(error)),
        };
        self.check()?;
        if !cards && (cfg!(target_os = "linux") || self.endpoint.is_remote()) {
            connection
                .client
                .subscribe(project_id.clone())
                .map_err(failure)?;
        }
        let creation = if super::connection::uses_card_creation(connection.welcome())
            && write
            && connection.supports("projects.rules")
            && connection.supports("agents.list")
            && connection.supports("tasks.create")
        {
            let rules = connection
                .client
                .call(wire::context::RulesQuery {
                    project_id: project_id.clone(),
                })
                .map_err(failure)?;
            if rules.project_id != project_id {
                Self::revoke(&mut connection, project_id, binding_id)
                    .map_err(|_| Phase::RevokeFailed)?;
                return Err(Phase::ProjectMismatch);
            }
            Some(Arc::new(NativeCreation {
                rules,
                agents: super::git_preview::selectable(
                    agents.as_deref().unwrap_or_default().to_vec(),
                ),
            }))
        } else {
            None
        };
        self.current()?.tasks.creation = creation;
        self.current()?.state.agents = agents;
        self.publish(&connection, &project)?;
        let mut heartbeat = Instant::now();
        loop {
            self.check()?;
            if self.forget.load(Ordering::Acquire) {
                Self::revoke(&mut connection, project_id, binding_id)?;
                return Err(Phase::Revoked);
            }
            if write && self.process_task(&mut connection, &project, &grant.request_id)? {
                self.publish(&connection, &project)?;
                continue;
            }
            // The grant can change even on an idle subscription with no task events.
            if heartbeat.elapsed() >= Duration::from_secs(1) {
                let reply = connection
                    .client
                    .call(AccessStatus {
                        request_id: grant.request_id.clone(),
                    })
                    .map_err(failure)?;
                if reply.state != AccessState::Granted {
                    return Err(phase(reply.state));
                }
                if (self.endpoint.is_remote()
                    && (reply.actions != actions
                        || reply.project_id.as_ref() != Some(&project_id)
                        || reply.binding_id.as_ref() != Some(&binding_id)))
                    || (interactions
                        && !reply.actions.iter().any(|action| action == "interactions"))
                    || (messages && !reply.actions.iter().any(|action| action == "messages"))
                    || (write && !reply.actions.iter().any(|action| action == "tasks.write"))
                    || !reply.actions.iter().any(|action| action == "tasks.read")
                {
                    return Err(Phase::Revoked);
                }
                heartbeat = Instant::now();
                self.publish(&connection, &project)?;
            } else if connection.readable().map_err(|_| Phase::Stale)?
                && connection.client.changed().map_err(failure)?
            {
                self.publish(&connection, &project)?;
            }
        }
    }

    fn publish(&self, connection: &Connection, project: &Resolved) -> Step<()> {
        self.check()?;
        let view = connection.client.view().ok_or(Phase::Stale)?;
        let mut shared = self.current()?;
        if self.forget.load(Ordering::Acquire) {
            return Ok(());
        }
        if shared.state.snapshot.as_ref().is_some_and(|old| {
            old.view.cursor.epoch == view.cursor.epoch && old.view.cursor.seq.0 == view.cursor.seq.0
        }) {
            return Ok(());
        }
        shared.state.phase = Phase::Ready;
        shared.state.snapshot = Some(Arc::new(Snapshot {
            creation: shared.tasks.creation.clone(),
            writable: shared.tasks.write,
            enqueue_context: cfg!(feature = "context-queue-test")
                && connection
                    .welcome()
                    .capabilities
                    .iter()
                    .any(|name| name == "context.enqueue"),
            confirm_context: cfg!(feature = "context-confirm-test")
                && matches!(connection.welcome().version.as_str(), "1.3" | "1.4")
                && ["context.confirm", "context.snapshot"]
                    .iter()
                    .all(|required| {
                        connection
                            .welcome()
                            .capabilities
                            .iter()
                            .any(|name| name == required)
                    }),
            restricted_execution: super::connection::restricted_execution(connection.welcome()),
            native_execution: super::connection::NativeExecution::from_welcome(
                connection.welcome(),
            ),
            configured_git: (self.endpoint.is_working() || self.endpoint.is_remote())
                && shared.tasks.write
                && project.confirmed
                && connection.configured_git(),
            missing_policy: (self.endpoint.is_working() || self.endpoint.is_remote())
                && !super::git_preview::effective_context(connection.welcome()),
            configured_context: (self.endpoint.is_working() || self.endpoint.is_remote())
                && shared.tasks.write
                && project.confirmed
                && connection.configured_context(),
            context: shared.tasks.write
                && project.confirmed
                && !self.endpoint.is_working()
                && matches!(connection.welcome().version.as_str(), "1.2" | "1.3" | "1.4")
                && connection
                    .welcome()
                    .capabilities
                    .iter()
                    .any(|name| name == "context")
                && shared.state.agents.as_ref().is_some_and(|agents| {
                    agents.iter().any(|agent| {
                        agent.backend == "fixture"
                            && agent.state == "available"
                            && agent.mode.as_deref() == Some("offline")
                            && agent.model.as_deref() == Some("scripted")
                    })
                }),
            messages: shared.tasks.messages,
            interactions: shared.tasks.interactions,
            session_id: shared.session_id,
            generation: self.generation,
            project: project.clone(),
            view: view.clone(),
        }));
        drop(shared);
        self.notify();
        Ok(())
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
#[test]
fn ssh_transport_requires_exact_remote_root() {
    let transport = Transport::Ssh {
        root: "/work/project".into(),
        profile: Default::default(),
        command: Arc::new(|| anyhow::bail!("Unexpected SSH connection")),
    };
    assert!(transport.matches(std::path::Path::new("/work/project")));
    for path in [
        "/work/project/",
        "/work/./project",
        "/work/project/subdir",
        r"/work\project",
    ] {
        assert!(!transport.matches(std::path::Path::new(path)), "{path}");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::policy::Consent;
    use serde_json::{Value, json};
    use std::{
        fs,
        io::{BufReader, Write},
        os::unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
        path::Path,
    };

    fn access(selection: &Selection) -> Access {
        Access {
            user_enabled: true,
            trusted: true,
            local: true,
            consent: Some(Consent {
                selection: selection.clone(),
                channel: crate::policy::Channel::Hub,
            }),
            ..Default::default()
        }
    }

    fn stand() -> Result<(tempfile::TempDir, Endpoint, UnixListener, Selection)> {
        let home = tempfile::tempdir()?;
        let root = home.path().join("demo");
        fs::create_dir(&root)?;
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700))?;
        let runtime = home.path().join("data/agent-hub/run");
        fs::create_dir_all(&runtime)?;
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
        let socket = runtime.join("ferron.sock");
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
        let endpoint = Endpoint::isolated("test", home.path())?;
        Ok((home, endpoint, listener, select("test", &[root], None)?))
    }

    struct Server(BufReader<UnixStream>);
    impl Server {
        fn accept(listener: &UnixListener) -> Result<Self> {
            listener.set_nonblocking(true)?;
            let end = Instant::now() + Duration::from_secs(5);
            let stream = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < end =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => return Err(error.into()),
                }
            };
            stream.set_read_timeout(Some(Duration::from_secs(4)))?;
            Ok(Self(BufReader::new(stream)))
        }
        fn hello(listener: &UnixListener) -> Result<Self> {
            let mut server = Self::accept(listener)?;
            let reply: Value = serde_json::from_str(
                include_str!("../../../../ferron/tests/fixtures/agent-hub/v1/hello.jsonl")
                    .lines()
                    .nth(1)
                    .context("hello")?,
            )?;
            server.reply("system.hello", reply["result"].clone())?;
            Ok(server)
        }
        fn reply(&mut self, method: &str, result: Value) -> Result<Value> {
            let request: Value = hub_protocol::read(&mut self.0)?;
            assert_eq!(request["method"], method);
            writeln!(
                self.0.get_mut(),
                "{}",
                json!({"jsonrpc":"2.0","id":request["id"],"result":result})
            )?;
            Ok(request["params"].clone())
        }
        fn grant(&mut self, root: &Path, bind: bool, epoch: &str) -> Result<()> {
            self.grant_with_agents(root, bind, epoch, json!([]))
        }
        fn grant_with_agents(
            &mut self,
            root: &Path,
            bind: bool,
            epoch: &str,
            agents: Value,
        ) -> Result<()> {
            let grant = json!({"request_id":"r","state":"granted","actions":["tasks.read"],"project_id":"A","binding_id":"handle"});
            if bind {
                let request = self.reply("access.bind", grant)?;
                assert_eq!(request["binding_id"], "handle");
                assert_eq!(request["root"], json!(root));
            } else {
                let request=self.reply("access.request",json!({"request_id":"r","state":"pending","actions":[],"deadline":"2099-01-01T00:00:00Z"}))?;
                assert_eq!(request["root"], json!(root));
                assert_eq!(request["actions"], json!(["tasks.read"]));
                assert_eq!(
                    self.reply("access.status", grant)?,
                    json!({"request_id":"r"})
                );
            }
            self.reply("projects.resolve",json!({"project_id":"A","canonical_root":root,"actual_root":root,"repository_id":"repo","confirmed":true}))?;
            assert_eq!(
                self.reply("agents.list", json!({"project_id":"A","agents":agents}))?,
                json!({"project_id":"A"})
            );
            assert_eq!(
                self.reply("events.subscribe", view(epoch, 1))?,
                json!({"project_id":"A"})
            );
            Ok(())
        }
        fn event(&mut self, epoch: &str, seq: u64) -> Result<()> {
            writeln!(
                self.0.get_mut(),
                "{}",
                json!({"jsonrpc":"2.0","method":"events.changed","params":view(epoch,seq)})
            )?;
            Ok(())
        }
    }

    fn view(epoch: &str, seq: u64) -> Value {
        json!({"project_id":"A","tasks":[{"task_id":"task","title":"A","status":"planned","revision":seq.to_string(),"archived":false,"allowed_actions":[]}],"active":[],"pending":[],"results":[],"queue":[],"cursor":{"epoch":epoch,"seq":seq.to_string()}})
    }
    fn wait(session: &Session, phase: Phase) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(4);
        while session.state().phase != phase {
            ensure!(
                Instant::now() < end,
                "expected {phase:?}, got {:?}",
                session.state().phase
            );
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn write_grant(listener: &UnixListener, root: &Path, bind: bool) -> Result<Server> {
        let mut server = Server::accept(listener)?;
        let hello=server.reply("system.hello",json!({"version":"1.1","app_version":"1.6","capabilities":["tasks.read","tasks.write"],"limits":{"frame_bytes":1048576,"prompt_bytes":16384,"title_bytes":256}}))?;
        assert_eq!(hello["max_version"], "1.2");
        let grant = json!({"request_id":"r","state":"granted","actions":["tasks.read","tasks.write"],"project_id":"A","binding_id":"handle"});
        let request = server.reply(
            if bind {
                "access.bind"
            } else {
                "access.request"
            },
            grant,
        )?;
        assert_eq!(request["root"], json!(root));
        if bind {
            assert_eq!(request["binding_id"], "handle")
        } else {
            assert_eq!(request["actions"], json!(["tasks.read", "tasks.write"]))
        }
        server.reply("projects.resolve",json!({"project_id":"A","canonical_root":root,"actual_root":root,"repository_id":"repo","confirmed":true}))?;
        server.reply("agents.list", json!({"project_id":"A","agents":[]}))?;
        server.reply("events.subscribe", view("one", if bind { 2 } else { 1 }))?;
        Ok(server)
    }

    #[test]
    fn lost_write_rebinds_before_lookup_and_never_resends() -> Result<()> {
        use std::task::{Context as PollContext, Poll, Waker};
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.request_write(access(&selection))?;
        let mut server = write_grant(&listener, &selection.canonical_root, false)?;
        wait(&session, Phase::Ready)?;
        let snapshot = session.state().snapshot.context("snapshot")?;
        let operation_id = operation();
        let mut reply = std::pin::pin!(session.submit(
            snapshot.clone(),
            tasks::Command::Create(wire::Create {
                project_id: snapshot.view.project_id.clone(),
                operation_id: operation_id.clone(),
                title: "One".into(),
                prompt: "Once".into()
            })
        ));
        let sent: Value = wire::read(&mut server.0)?;
        assert_eq!(sent["method"], "tasks.create");
        drop(server);
        let mut rebound = write_grant(&listener, &selection.canonical_root, true)?;
        let mut created = view("one", 1)["tasks"][0].clone();
        created["title"] = sent["params"]["title"].clone();
        let request = rebound.reply(
            "operations.get",
            json!({"operation_id":operation_id,"project_id":"A","task":created,"active":null}),
        )?;
        assert_eq!(request["operation_id"], sent["params"]["operation_id"]);
        assert_eq!(request["project_id"], "A");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Poll::Ready(value) = reply
                .as_mut()
                .poll(&mut PollContext::from_waker(Waker::noop()))
            {
                assert!(
                    matches!(value,Ok(tasks::Response::Receipt(receipt)) if receipt.operation_id==operation_id)
                );
                break;
            }
            ensure!(Instant::now() < deadline, "missing reconciliation");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!session.is_current(&snapshot));
        assert_eq!(
            session
                .state()
                .snapshot
                .context("new view")?
                .view
                .cursor
                .seq
                .0,
            2
        );
        Ok(())
    }
    #[test]
    fn messages_all_requires_one_revision_and_restarts_at_zero() -> Result<()> {
        let project = wire::ProjectId("A".into());
        let actions = vec![
            "tasks.read".to_owned(),
            "tasks.write".to_owned(),
            "messages".to_owned(),
        ];
        let page = |revision: &str, offset: usize, text: &str, next: Option<usize>| {
            json!({
                "project_id":"A","task_id":"task","revision":revision,"rules_revision":"1",
                "offset":offset,"next_offset":next,"paused":true,"allowed_actions":["messages.resume"],"messages":[text]
            })
        };
        let mut input = Vec::new();
        for (index,result) in [
            json!({"version":"1.1","app_version":"1.6","capabilities":actions,"limits":{"frame_bytes":1048576,"prompt_bytes":16384,"title_bytes":256}}),
            json!({"request_id":"r","state":"granted","actions":actions,"project_id":"A","binding_id":"handle"}),
            view("one",1),page("1",0,"discard",Some(1)),page("2",1,"new",None),
            view("one",2),page("2",0,"first",Some(1)),page("2",1,"second",None)
        ].into_iter().enumerate(){
            wire::write(&mut input,&json!({"jsonrpc":"2.0","id":(index+1).to_string(),"result":result}))?;
        }
        let mut output = Vec::new();
        let mut client = hub_client::Client::new(input.as_slice(), &mut output);
        client
            .hello_write()
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        client
            .call(wire::AccessRequest {
                root: "/test".into(),
                operation_id: operation(),
                actions,
            })
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        client
            .subscribe(project.clone())
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert!(matches!(
            client.messages_all(project.clone(), "task".into()),
            Err(hub_client::Error::Protocol(Kind::StaleRevision))
        ));
        assert!(client.view().is_none());
        client
            .subscribe(project.clone())
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let messages = client
            .messages_all(project, "task".into())
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!(messages.messages, ["first", "second"]);
        assert!(messages.paused && messages.next_offset.is_none());
        let mut sent = output.as_slice();
        for method in [
            "system.hello",
            "access.request",
            "events.subscribe",
            "messages.list",
            "messages.list",
            "events.subscribe",
            "messages.list",
            "messages.list",
        ] {
            let frame: Value = wire::read(&mut sent)?;
            assert_eq!(frame["method"], method);
            if method == "messages.list" {
                let params = &frame["params"];
                match frame["id"].as_str() {
                    Some("4" | "7") => {
                        assert!(params["offset"].is_null() && params["expected_revision"].is_null())
                    }
                    Some("5" | "8") => {
                        assert_eq!(params["offset"], 1);
                        assert_eq!(
                            params["expected_revision"],
                            if frame["id"] == "5" { "1" } else { "2" }
                        );
                    }
                    _ => anyhow::bail!("unexpected request"),
                }
            }
        }
        Ok(())
    }
    #[test]
    fn unresolved_selection_requires_current_access_and_matching_finish() -> Result<()> {
        for (disabled, revision) in [
            (true, None),
            (false, None),
            (true, Some(4)),
            (false, Some(4)),
        ] {
            let (_home, endpoint, listener, selection) = stand()?;
            let mut session = Session::new(endpoint, selection.clone())?;
            session.request_write(access(&selection))?;
            let _server = write_grant(&listener, &selection.canonical_root, false)?;
            wait(&session, Phase::Ready)?;
            let snapshot = session.state().snapshot.context("snapshot")?;
            let pending = operation();
            let seed = |session: &Session| -> Result<()> {
                session
                    .shared
                    .lock()
                    .map_err(|_| anyhow::anyhow!("session poisoned"))?
                    .tasks
                    .seed_manual_review(
                        snapshot.project.actual_root.clone(),
                        pending.clone(),
                        revision,
                    );
                Ok(())
            };
            seed(&session)?;
            session.finish_start_lookup(&operation());
            assert_eq!(session.enqueue_revision(&pending), revision);
            assert_eq!(
                session.begin_start_lookup(&snapshot),
                Some(("task".into(), pending.clone(), true))
            );
            assert!(session.begin_start_lookup(&snapshot).is_none());
            seed(&session)?;
            session.finish_start_lookup(&pending);
            assert!(session.begin_start_lookup(&snapshot).is_none());
            seed(&session)?;
            let mut denied = access(&selection);
            denied.user_enabled = !disabled;
            denied.trusted = disabled;
            assert!(session.connect(denied).is_err());
            assert_eq!(session.state().phase, Phase::Denied);
            assert!(session.begin_start_lookup(&snapshot).is_none());
            assert!(!session.can_check_start(&snapshot, "task", &pending));
            session.forget(access(&selection));
            assert_eq!(session.enqueue_revision(&pending), None);
        }
        Ok(())
    }

    #[test]
    fn pending_enqueue_cannot_follow_a_profile_switch() -> Result<()> {
        let (home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.request_write(access(&selection))?;
        let _server = write_grant(&listener, &selection.canonical_root, false)?;
        wait(&session, Phase::Ready)?;
        let snapshot = session.state().snapshot.context("snapshot")?;
        let pending = operation();
        session
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("session poisoned"))?
            .tasks
            .seed_manual_review(
                snapshot.project.actual_root.clone(),
                pending.clone(),
                Some(1),
            );

        let (_other_home, endpoint, listener, _) = stand()?;
        let mut other = Session::new(endpoint, selection.clone())?;
        other.request_write(access(&selection))?;
        let _other_server = write_grant(&listener, &selection.canonical_root, false)?;
        wait(&other, Phase::Ready)?;
        let current = other.state().snapshot.context("second profile")?;
        assert!(other.begin_start_lookup(&current).is_none());
        assert!(session.begin_start_lookup(&current).is_none());
        assert!(!other.can_check_start(&current, "task", &pending));
        let moved = home.path().with_extension("moved");
        fs::rename(home.path(), &moved)?;
        fs::rename(&moved, home.path())?;
        assert!(session.begin_start_lookup(&snapshot).is_none());
        assert!(!session.can_check_start(&snapshot, "task", &pending));
        Ok(())
    }

    #[test]
    fn ssh_decision_scope_without_messages_does_not_expand_rights() {
        let mut queue = tasks::Queue::default();
        queue.set_scope(AccessScope::WriteWithMessages, true);
        assert!(queue.messages);
        queue.set_scope(AccessScope::WriteWithDecisions, true);
        assert!(queue.messages);
        queue.set_scope(AccessScope::WriteWithDecisions, false);
        assert_eq!(
            queue.actions(),
            ["tasks.read", "tasks.write", "interactions"]
        );
        queue.set_scope(AccessScope::Write, false);
        assert_eq!(queue.actions(), ["tasks.read", "tasks.write"]);
        queue.set_scope(AccessScope::Read, false);
        assert_eq!(queue.actions(), ["tasks.read"]);
    }

    #[test]
    fn remote_resume_same_run() -> Result<()> {
        remote_queue_session(true, "local-check", false)
    }

    #[test]
    fn legacy_remote_does_not_send_unverified_start() -> Result<()> {
        remote_queue_session(false, "local-check", false)
    }

    #[test]
    fn remote_rejects_replaced_workflow_even_with_matching_snapshot() -> Result<()> {
        remote_queue_session(true, "different-check", false)
    }

    #[test]
    fn remote_messages_require_explicit_scope_and_survive_reconnect() -> Result<()> {
        remote_queue_session(true, "local-check", true)
    }

    fn remote_queue_session(effective: bool, command: &str, messages: bool) -> Result<()> {
        let home = tempfile::tempdir()?;
        let socket = home.path().join("bridge");
        let listener = UnixListener::bind(&socket)?;
        let selection = Selection {
            machine: "ssh://tester@host:2222".into(),
            profile: "fingerprint".into(),
            canonical_root: "/work/project".into(),
        };
        let mut grant = access(&selection);
        grant.local = false;
        let transport = Transport::Ssh {
            root: selection.canonical_root.clone(),
            profile: Default::default(),
            command: Arc::new(move || {
                let mut command = std::process::Command::new("python3");
                command
                    .args([
                        "-IB",
                        "-c",
                        r#"
import socket, sys, select
client = socket.socket(fileno=0)
server = socket.socket(socket.AF_UNIX)
server.connect(sys.argv[1])
while True:
    for stream in select.select([server, client], [], [])[0]:
        data = stream.recv(65536)
        if not data:
            sys.exit(0)
        (client if stream is server else server).sendall(data)
"#,
                    ])
                    .arg(&socket);
                Ok(command)
            }),
        };
        let mut session = Session::with_transport(transport, selection)?;
        let active = json!({"task_id":"task","run_token":"same","run":1,"role":"agent"});
        let remote_id = uuid::Uuid::new_v4().simple().to_string().repeat(2);
        let subscribe = |bind: bool| -> Result<Server> {
            let mut server = Server::accept(&listener)?;
            let mut hello = super::super::git_preview::working_hello();
            hello.capabilities.retain(|name| {
                !name.starts_with("local.profile.")
                    && !name.starts_with("acp")
                    && (messages || name != "messages")
                    && (effective || name != "context.effective")
            });
            hello
                .capabilities
                .extend(["remote".into(), format!("remote.profile.{remote_id}")]);
            let hello = server.reply("system.hello", serde_json::to_value(hello)?)?;
            assert_eq!(hello["client"], "ferron-remote");
            let rights = if messages {
                json!(["tasks.read", "tasks.write", "messages"])
            } else {
                json!(["tasks.read", "tasks.write"])
            };
            let request=server.reply(if bind{"access.bind"}else{"access.request"},json!({"request_id":"r","state":"granted","actions":rights,"project_id":"A","binding_id":"handle"}))?;
            if !bind {
                assert_eq!(request["actions"], rights);
            } else {
                assert_eq!(request["binding_id"], "handle");
            }
            server.reply("projects.resolve",json!({"project_id":"A","canonical_root":"/work/project","actual_root":"/work/project","repository_id":"repo","confirmed":true}))?;
            server.reply("agents.list", json!({"project_id":"A","agents":[]}))?;
            let mut snapshot = view("one", if bind { 2 } else { 1 });
            snapshot["tasks"][0]["allowed_actions"] = json!(["queue.resume"]);
            if bind {
                snapshot["active"] = json!([active]);
            }
            server.reply("events.subscribe", snapshot)?;
            Ok(server)
        };
        if messages {
            session.request_messages(grant)?;
        } else {
            session.request_write(grant)?;
        }
        let mut first = subscribe(false)?;
        wait(&session, Phase::Ready)?;
        let snapshot = session.state().snapshot.context("snapshot")?;
        assert_eq!(snapshot.messages, messages);
        let operation_id = operation();
        let project_id = snapshot.view.project_id.clone();
        let resume = tasks::Command::QueueResume(wire::QueueResume {
            project_id: project_id.clone(),
            task_id: "task".into(),
            expected_revision: wire::Counter(1),
            operation_id: operation_id.clone(),
            rules_revision: wire::Counter(7),
            preview_id: "followup:test".into(),
        });
        if !effective {
            assert!(snapshot.missing_policy);
            let start = tasks::Command::Start(wire::Start {
                project_id: snapshot.view.project_id.clone(),
                operation_id: operation(),
                task_id: "task".into(),
                expected_revision: wire::Counter(1),
                rules_revision: wire::Counter(7),
                preview_id: "preview".into(),
            });
            assert!(matches!(
                smol::block_on(session.submit(snapshot.clone(), start)),
                Err(wire::Kind::StaleRevision)
            ));
            let rejected = session.submit(snapshot, resume);
            assert!(matches!(
                smol::block_on(rejected),
                Err(wire::Kind::Unsupported)
            ));
            return Ok(());
        }
        assert!(!snapshot.missing_policy);

        let preview = session.submit(
            snapshot.clone(),
            tasks::Command::Preview(wire::Preview {
                project_id,
                task_id: "task".into(),
                expected_revision: wire::Counter(1),
                action: Some("queue.resume".into()),
                index: None,
                run: None,
                instructions: None,
            }),
        );
        first.reply(
            "tasks.get",
            json!({"project_id":"A","task":snapshot.view.tasks.first(),"git_mode":"workspace","backend":"pi","options":{"mode":"max"}}),
        )?;
        first.reply("projects.rules",json!({"project_id":"A","rules_revision":"7","enabled":false,"text":"","isolate_new_tasks":false,"workflow":{"command":"local-check"}}))?;
        let frame: Value = wire::read(&mut first.0)?;
        assert_eq!(frame["method"], "tasks.preview");
        let request: wire::context::FollowupPreview =
            serde_json::from_value(frame["params"].clone())?;
        let mut plan: wire::context::FollowupPlan = serde_json::from_value(json!({
            "project_id":"A","task_id":"task","revision":"1","rules_revision":"7","agent":"pi","prompt":"Check","base":"workspace","policy":"configured","preview_id":"followup:test","allowed_actions":["queue.resume"],"snapshot_sha256":"",
            "execution":{"agent":"pi","cli":"/test/pi","mode":"max","policy":"configured","approval":"provider","network":true,"checks":[command],"workspace":"workspace","source_writable":true,
                "effective":{"mode":"max","approval":"default","network":true,"source_writable":true,"effort":null}}
        }))?;
        plan.snapshot_sha256 = request
            .snapshot(&plan)
            .map_err(|_| anyhow::anyhow!("snapshot"))?;
        writeln!(
            first.0.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0","id":frame["id"],"result":plan})
        )?;
        let result = smol::block_on(preview);
        if command != "local-check" {
            assert!(matches!(result, Err(wire::Kind::StaleResult)));
            return Ok(());
        }
        assert!(matches!(result, Ok(tasks::Response::Plan(..))));
        let reply = session.submit(snapshot, resume);
        let sent: Value = wire::read(&mut first.0)?;
        assert_eq!(sent["method"], "queue.resume");
        assert_eq!(
            sent["params"]["operation_id"],
            serde_json::to_value(&operation_id)?
        );
        assert_eq!(sent["params"]["snapshot_sha256"], plan.snapshot_sha256);
        drop(first);
        let mut owner = subscribe(true)?;
        let lookup=owner.reply("operations.get",json!({"operation_id":operation_id,"project_id":"A","task":view("one",2)["tasks"][0],"active":active}))?;
        assert_eq!(lookup["operation_id"], sent["params"]["operation_id"]);
        let Ok(tasks::Response::Receipt(receipt)) = smol::block_on(reply) else {
            anyhow::bail!("Missing SSH receipt")
        };
        let run = receipt.active.context("missing run")?;
        assert_eq!(run.run_token.0, "same");
        assert_eq!(run.task_id, "task");
        Ok(())
    }

    #[test]
    fn plain_start_survives_owner_replacement_before_lookup() -> Result<()> {
        start_after_channel_loss(false)
    }

    #[test]
    fn plain_start_survives_disconnect_before_receipt() -> Result<()> {
        start_after_channel_loss(true)
    }

    fn start_after_channel_loss(disconnect: bool) -> Result<()> {
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.request_write(access(&selection))?;
        let mut server = write_grant(&listener, &selection.canonical_root, false)?;
        wait(&session, Phase::Ready)?;
        let snapshot = session.state().snapshot.context("snapshot")?;
        let operation_id = operation();
        let start = tasks::Command::Start(wire::Start {
            project_id: snapshot.view.project_id.clone(),
            operation_id: operation_id.clone(),
            task_id: "task".into(),
            expected_revision: wire::Counter(1),
            rules_revision: wire::Counter(1),
            preview_id: "preview".into(),
        });
        let _result = session.submit(snapshot, start);
        let sent: Value = wire::read(&mut server.0)?;
        assert_eq!(sent["method"], "tasks.start");
        let mut owner = if disconnect {
            session.disconnect();
            drop(server);
            session.connect(access(&selection))?;
            write_grant(&listener, &selection.canonical_root, true)?
        } else {
            drop(server);
            let mut replacement = Server::accept(&listener)?;
            replacement.reply("system.hello",json!({"version":"1.1","app_version":"1.6","capabilities":["tasks.read","tasks.write"],"limits":{"frame_bytes":1048576,"prompt_bytes":16384,"title_bytes":256}}))?;
            let bind: Value = wire::read(&mut replacement.0)?;
            assert_eq!(bind["method"], "access.bind");
            writeln!(
                replacement.0.get_mut(),
                "{}",
                json!({"jsonrpc":"2.0","id":bind["id"],"error":{"code":-32000,"message":"Request rejected","data":{"kind":Kind::AccessDenied}}})
            )?;
            wait(&session, Phase::Revoked)?;
            session.request_write(access(&selection))?;
            write_grant(&listener, &selection.canonical_root, false)?
        };
        wait(&session, Phase::Ready)?;
        let current = session.state().snapshot.context("fresh snapshot")?;
        let (task, operation, manual) =
            session.begin_start_lookup(&current).context("lost UUID")?;
        assert_eq!(task, "task");
        assert_eq!(operation, operation_id);
        assert!(!manual);
        let lookup = session.submit(
            current.clone(),
            tasks::Command::Lookup(wire::OperationGet {
                project_id: current.view.project_id.clone(),
                operation_id: operation.clone(),
            }),
        );
        let query = owner.reply("operations.get",json!({"operation_id":operation,"project_id":"A","task":view("one",1)["tasks"][0],"active":null}))?;
        assert_eq!(query["operation_id"], sent["params"]["operation_id"]);
        assert!(matches!(
            smol::block_on(lookup),
            Err(wire::Kind::OutcomeUnknown)
        ));
        Ok(())
    }

    #[test]
    fn lost_start_and_lost_lookup_only_retry_the_receipt() -> Result<()> {
        use std::task::{Context as PollContext, Poll, Waker};
        for failure in [
            None,
            Some(Kind::OutcomeUnknown),
            Some(Kind::OperationConflict),
        ] {
            let (_home, endpoint, listener, selection) = stand()?;
            let mut session = Session::new(endpoint, selection.clone())?;
            session.request_write(access(&selection))?;
            let mut server = write_grant(&listener, &selection.canonical_root, false)?;
            wait(&session, Phase::Ready)?;
            let snapshot = session.state().snapshot.context("snapshot")?;
            let operation_id = operation();
            let start = tasks::Command::Start(wire::Start {
                project_id: snapshot.view.project_id.clone(),
                operation_id: operation_id.clone(),
                task_id: "task".into(),
                expected_revision: wire::Counter(1),
                rules_revision: wire::Counter(1),
                preview_id: "preview".into(),
            });
            let mut result = std::pin::pin!(session.submit(snapshot.clone(), start));
            let sent: Value = wire::read(&mut server.0)?;
            assert_eq!(sent["method"], "tasks.start");
            drop(server);
            let mut rebound = write_grant(&listener, &selection.canonical_root, true)?;
            let lookup: Value = wire::read(&mut rebound.0)?;
            assert_eq!(lookup["method"], "operations.get");
            assert_eq!(
                lookup["params"]["operation_id"],
                sent["params"]["operation_id"]
            );
            if let Some(kind) = failure {
                writeln!(
                    rebound.0.get_mut(),
                    "{}",
                    json!({"jsonrpc":"2.0","id":lookup["id"],"error":{"code":-32000,"message":"Request rejected","data":{"kind":kind}}})
                )?;
            }
            drop(rebound);
            let mut owner = write_grant(&listener, &selection.canonical_root, true)?;
            wait(&session, Phase::Ready)?;
            let mut context = PollContext::from_waker(Waker::noop());
            assert!(
                matches!(result.as_mut().poll(&mut context),Poll::Ready(Err(kind)) if kind==failure.unwrap_or(Kind::OutcomeUnknown))
            );
            let current = session.state().snapshot.context("reconnected")?;
            assert_eq!(current.session_id, snapshot.session_id);
            let mut manual = std::pin::pin!(session.submit(
                current.clone(),
                tasks::Command::Lookup(wire::OperationGet {
                    project_id: current.view.project_id.clone(),
                    operation_id: operation_id.clone()
                })
            ));
            let request=owner.reply("operations.get",json!({"operation_id":operation_id,"project_id":"A","task":view("one",2)["tasks"][0],"active":null}))?;
            assert_eq!(request, lookup["params"]);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Poll::Ready(value) = manual.as_mut().poll(&mut context) {
                    assert!(
                        matches!(value,Ok(tasks::Response::Receipt(receipt)) if receipt.operation_id==operation_id)
                    );
                    break;
                }
                ensure!(Instant::now() < deadline, "missing receipt");
                thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(())
    }
    #[test]
    fn invalidated_write_view_opens_new_channel_before_subscribing() -> Result<()> {
        for kind in [Kind::StaleRevision, Kind::OutcomeUnknown, Kind::Unavailable] {
            let (_home, endpoint, listener, selection) = stand()?;
            let mut session = Session::new(endpoint, selection.clone())?;
            session.request_write(access(&selection))?;
            let mut server = write_grant(&listener, &selection.canonical_root, false)?;
            wait(&session, Phase::Ready)?;
            let snapshot = session.state().snapshot.context("snapshot")?;
            let project_id = snapshot.view.project_id.clone();
            let command = if kind == Kind::OutcomeUnknown {
                tasks::Command::Lookup(wire::OperationGet {
                    project_id,
                    operation_id: operation(),
                })
            } else {
                tasks::Command::Preview(wire::Preview {
                    index: None,
                    project_id,
                    task_id: "task".into(),
                    expected_revision: wire::Counter(1),
                    action: Some("start".into()),
                    run: None,
                    instructions: None,
                })
            };
            let mut reply = std::pin::pin!(session.submit(snapshot.clone(), command));
            let sent: Value = wire::read(&mut server.0)?;
            assert_eq!(
                sent["method"],
                if kind == Kind::OutcomeUnknown {
                    "operations.get"
                } else {
                    "tasks.preview"
                }
            );
            if kind == Kind::Unavailable {
                drop(server)
            } else {
                writeln!(
                    server.0.get_mut(),
                    "{}",
                    json!({"jsonrpc":"2.0","id":sent["id"],"error":{"code":-32000,"message":"Request rejected","data":{"kind":kind}}})
                )?;
            }
            let _rebound = write_grant(&listener, &selection.canonical_root, true)?;
            wait(&session, Phase::Ready)?;
            assert!(!session.is_current(&snapshot));
            assert!(
                matches!(reply.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())),std::task::Poll::Ready(Err(error)) if error==kind)
            );
        }
        Ok(())
    }

    #[test]
    fn write_requires_version_and_capability_before_sending_root() -> Result<()> {
        use std::io::BufRead;
        for (version, capabilities, request) in [
            (
                "1.0",
                json!(["tasks.read", "tasks.write"]),
                Session::request_write as fn(&mut Session, Access) -> Result<()>,
            ),
            ("1.1", json!(["tasks.read"]), Session::request_write),
            (
                "1.1",
                json!(["tasks.read", "tasks.write"]),
                Session::request_messages,
            ),
            (
                "1.1",
                json!(["tasks.read", "tasks.write", "messages"]),
                Session::request_interactions,
            ),
        ] {
            let (_home, endpoint, listener, selection) = stand()?;
            let mut session = Session::new(endpoint, selection.clone())?;
            request(&mut session, access(&selection))?;
            let mut server = Server::accept(&listener)?;
            server.reply("system.hello",json!({"version":version,"app_version":"1.6","capabilities":capabilities,"limits":{"frame_bytes":1048576,"prompt_bytes":16384,"title_bytes":256}}))?;
            wait(&session, Phase::Incompatible)?;
            assert!(server.0.fill_buf()?.is_empty());
        }
        Ok(())
    }
    #[test]
    fn incompatible_and_stalled_services_do_not_receive_project_details() -> Result<()> {
        use std::io::Read;
        for stalled in [false, true] {
            let (_home, endpoint, listener, selection) = stand()?;
            let mut session = Session::new(endpoint, selection.clone())?;
            session.connect(access(&selection))?;
            let (mut peer, _) = listener.accept()?;
            peer.set_read_timeout(Some(Duration::from_secs(8)))?;
            let mut reader = BufReader::new(peer.try_clone()?);
            let request: Value = hub_protocol::read(&mut reader)?;
            assert_eq!(request["method"], "system.hello");
            if !stalled {
                let welcome =
                    include_str!("../../../../ferron/tests/fixtures/agent-hub/v1/hello.jsonl")
                        .lines()
                        .nth(1)
                        .context("welcome")?
                        .replace(r#""1.0""#, r#""2.0""#);
                writeln!(peer, "{welcome}")?;
            }
            assert_eq!(reader.read(&mut [0])?, 0);
            wait(
                &session,
                if stalled {
                    Phase::TimedOut
                } else {
                    Phase::Incompatible
                },
            )?;
            assert!(session.state().agents.is_none() && !session.has_binding());
        }
        Ok(())
    }

    #[test]
    fn cli_metadata_is_scoped_to_the_current_grant() -> Result<()> {
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        let mut agents = ["claude", "codex", "qwen", "hermes", "opencode", "pi"]
            .map(|backend| json!({"backend": backend,"state":"available"}))
            .to_vec();
        agents.push(json!({"backend":"future-cli","state":"future","extra":true,"mode":"offline","model":"test","authorization":"unknown","limits":{"parallel":2,"prompt_bytes":4096}}));
        server.grant_with_agents(
            &selection.canonical_root,
            false,
            "start",
            Value::Array(agents),
        )?;
        wait(&session, Phase::Ready)?;
        let rows = session.state().agents.context("missing agents")?;
        assert_eq!(rows.len(), 7);
        assert!(
            rows.iter()
                .take(6)
                .all(|row| row.authorization.is_none() && row.model.is_none())
        );
        let future = rows.last().context("missing future CLI")?;
        assert_eq!(future.backend, "future-cli");
        assert_eq!(future.mode.as_deref(), Some("offline"));
        assert_eq!(future.model.as_deref(), Some("test"));
        assert_eq!(future.limits.as_ref().context("limits")?.parallel, 2);
        session.disconnect();
        assert!(session.state().agents.is_none() && session.state().welcome.is_none());
        Ok(())
    }

    #[test]
    fn restored_profile_requires_a_new_grant() -> Result<()> {
        let (home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "first")?;
        wait(&session, Phase::Ready)?;
        assert_eq!(
            session
                .state()
                .welcome
                .as_ref()
                .context("hello")?
                .app_version,
            "0.0.0-test"
        );
        assert!(
            session
                .state()
                .agents
                .is_some_and(|agents| agents.is_empty())
        );
        session.disconnect();
        let moved = home.path().with_extension("moved");
        fs::rename(home.path(), &moved)?;
        fs::rename(&moved, home.path())?;
        assert_eq!(session.state().phase, Phase::ProfileChanged);
        assert!(!session.can_reconnect(&selection));
        assert!(session.connect(access(&selection)).is_err());
        assert!(!session.has_binding());
        drop(session);
        let mut fresh = Session::new(Endpoint::isolated("test", home.path())?, selection.clone())?;
        assert!(fresh.connect(Access::default()).is_err());
        fresh.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "second")?;
        wait(&fresh, Phase::Ready)
    }

    #[test]
    fn event_gap_requires_snapshot() -> Result<()> {
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "one")?;
        wait(&session, Phase::Ready)?;
        let first = session.state().snapshot.context("first")?;
        server.event("one", 1)?;
        // The heartbeat lets the worker consume the duplicate before we send the next event.
        server.reply(
            "access.status",
            json!({"request_id":"r","state":"granted","actions":["tasks.read"],"project_id":"A","binding_id":"handle"}),
        )?;
        assert!(session.is_current(&first));
        let next_event = |server: &mut Server, snapshot: &Snapshot| -> Result<Arc<Snapshot>> {
            server.event(&snapshot.view.cursor.epoch, 2)?;
            let end = Instant::now() + Duration::from_secs(2);
            while session.is_current(snapshot) {
                ensure!(Instant::now() < end, "No event on the subscription");
                thread::sleep(Duration::from_millis(5));
            }
            let updated = session.state().snapshot.context("Missing updated view")?;
            assert_eq!(updated.generation, snapshot.generation);
            assert_eq!(updated.view.cursor.seq.0, 2);
            let [task] = updated.view.tasks.as_slice() else {
                anyhow::bail!("Expected exactly one task on the subscription");
            };
            assert_eq!(task.revision.0, 2);
            Ok(updated)
        };
        let mut previous = next_event(&mut server, &first)?;
        for (epoch, seq) in [
            ("one", 4),
            ("two", 3),
            ("three", 3),
            ("four", 3),
            ("five", 3),
        ] {
            server.event(epoch, seq)?;
            wait(&session, Phase::Stale)?;
            assert!(session.state().snapshot.is_none());
            server = Server::hello(&listener)?;
            server.grant(&selection.canonical_root, true, epoch)?;
            wait(&session, Phase::Ready)?;
            let current = session.state().snapshot.context("new snapshot")?;
            assert_eq!(current.view.cursor.epoch, epoch);
            assert_eq!(current.view.cursor.seq.0, 1);
            assert!(current.generation > previous.generation);
            assert!(!session.is_current(&previous));
            previous = next_event(&mut server, &current)?;
        }
        drop(server);
        wait(&session, Phase::Stale)?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, true, "third")?;
        wait(&session, Phase::Ready)?;
        server.reply(
            "access.status",
            json!({"request_id":"r","state":"revoked","actions":[]}),
        )?;
        wait(&session, Phase::Revoked)?;
        assert!(!session.has_binding());
        assert!(session.state().snapshot.is_none());
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.reply(
            "access.request",
            json!({"request_id":"new","state":"denied","actions":[]}),
        )?;
        wait(&session, Phase::Denied)
    }

    #[test]
    fn reconnect_invalidates_old_ticket_and_forget_revokes() -> Result<()> {
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "one")?;
        wait(&session, Phase::Ready)?;
        let ticket = session.state().snapshot.context("missing view")?;
        assert!(session.is_current(&ticket));
        session.disconnect();
        assert!(!session.is_current(&ticket));
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, true, "one")?;
        wait(&session, Phase::Ready)?;
        assert!(!session.is_current(&ticket));
        session.forget(access(&selection));
        assert!(session.state().snapshot.is_none());
        let params = server.reply(
            "access.revoke",
            json!({"request_id":"r","state":"revoked","actions":[]}),
        )?;
        assert_eq!(params["binding_id"], "handle");
        wait(&session, Phase::Revoked)
    }

    #[test]
    fn forget_disconnected_or_recovering_only_binds_and_revokes() -> Result<()> {
        for recovering in [false, true] {
            let (_home, endpoint, listener, selection) = stand()?;
            let mut session = Session::new(endpoint, selection.clone())?;
            session.connect(access(&selection))?;
            let mut server = Server::hello(&listener)?;
            server.grant(&selection.canonical_root, false, "start")?;
            wait(&session, Phase::Ready)?;
            if recovering {
                drop(server);
                wait(&session, Phase::Stale)?
            } else {
                session.disconnect()
            }
            session.forget(access(&selection));
            assert!(session.state().snapshot.is_none() && !session.has_binding());
            assert_ne!(session.state().phase, Phase::RevokeFailed);
            let mut revoke = Server::hello(&listener)?;
            let request=revoke.reply("access.bind",json!({"state":"granted","request_id":"r","binding_id":"handle","actions":["tasks.read"],"project_id":"A"}))?;
            assert_eq!(request["root"], json!(selection.canonical_root));
            assert_eq!(request["binding_id"], "handle");
            let params = revoke.reply(
                "access.revoke",
                json!({"state":"revoked","request_id":"r","actions":[]}),
            )?;
            assert_eq!(params["binding_id"], "handle");
            assert_eq!(params["project_id"], "A");
            wait(&session, Phase::Revoked)?;
        }
        Ok(())
    }

    #[test]
    fn trust_loss_during_delayed_bind_stops_revoke() -> Result<()> {
        use std::io::Read;

        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "start")?;
        wait(&session, Phase::Ready)?;
        session.disconnect();
        session.forget(access(&selection));
        let mut pending = Server::hello(&listener)?;
        let request: Value = hub_protocol::read(&mut pending.0)?;
        assert_eq!(request["method"], "access.bind");
        assert_eq!(session.state().phase, Phase::Forgetting);
        assert!(session.state().snapshot.is_none() && !session.has_binding());
        drop(session);
        assert_eq!(pending.0.read(&mut [0])?, 0);
        Ok(())
    }

    #[test]
    fn forgetting_without_trust_or_service_removes_only_local_access() -> Result<()> {
        for trusted in [true, false] {
            let (_home, endpoint, listener, selection) = stand()?;
            let mut session = Session::new(endpoint, selection.clone())?;
            session.connect(access(&selection))?;
            let mut server = Server::hello(&listener)?;
            server.grant(&selection.canonical_root, false, "start")?;
            wait(&session, Phase::Ready)?;
            session.disconnect();
            if trusted {
                drop(listener);
                session.forget(access(&selection));
            } else {
                session.forget(Access::default());
                assert!(
                    listener
                        .accept()
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
                );
            }
            wait(&session, Phase::RevokeFailed)?;
            assert!(!session.has_binding() && session.state().snapshot.is_none());
        }
        Ok(())
    }

    #[cfg(feature = "ferron-tests")]
    #[test]
    #[ignore = "requires the isolated Desktop controlled by agent-hub-project.py"]
    fn forgotten_binding_is_rejected_by_real_hub() -> Result<()> {
        ensure!(Path::new("/.dockerenv").exists(), "Docker fixture required");
        let profile = Path::new("/tmp/isolated");
        let endpoint = Endpoint::isolated("test", profile)?;
        let selection = select("test", &[PathBuf::from("/tmp/A/demo/src")], None)?;
        let mut session = Session::new(endpoint.clone(), selection.clone())?;
        session.connect(access(&selection))?;
        wait(&session, Phase::Ready)?;
        let snapshot = session.state().snapshot.context("No snapshot")?;
        assert_eq!(snapshot.project.actual_root, "/tmp/A/demo/src");
        assert_eq!(snapshot.project.canonical_root, "/tmp/A/demo");
        assert_eq!(
            snapshot
                .view
                .tasks
                .iter()
                .map(|task| task.title.as_str())
                .collect::<Vec<_>>(),
            ["Only A"]
        );
        let (binding_id, _) = session
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("Session unavailable"))?
            .binding
            .clone()
            .context("Missing grant")?;
        session.disconnect();
        session.forget(access(&selection));
        wait(&session, Phase::Revoked)?;
        let mut peer = endpoint.connect(
            &access(&selection),
            &selection,
            Launch::AttachOnly,
            Arc::default(),
        )?;
        let result = peer.client.call(Bind {
            root: snapshot.project.actual_root.clone(),
            binding_id,
            operation_id: operation(),
        });
        ensure!(
            matches!(result,Err(hub_client::Error::Remote(error)) if error.data.kind==Kind::AccessDenied),
            "Expected access_denied for a forgotten grant"
        );
        Ok(())
    }

    #[cfg(feature = "ferron-tests")]
    #[test]
    #[ignore = "requires G02_RESUME in agent-hub-project.py"]
    fn pending_decision_survives_ferron_restart() -> Result<()> {
        ensure!(Path::new("/.dockerenv").exists(), "Docker fixture required");
        let profile = Path::new("/tmp/isolated");
        let root = profile.join("repo");
        let selection = select("test", std::slice::from_ref(&root), None)?;
        let mut session = Session::new(Endpoint::isolated("test", profile)?, selection.clone())?;
        let until = |condition: &dyn Fn() -> bool| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !condition() {
                ensure!(Instant::now() < deadline, "Desktop handshake timed out");
                thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        };
        let mode = std::env::var("G02_RESUME")?;
        let decision = matches!(mode.as_str(), "open" | "closed" | "permission");
        let identity = |snapshot: &Snapshot| -> Result<_> {
            let view = &snapshot.view;
            ensure!(Path::new(&snapshot.project.canonical_root) == root);
            let ([task], [active]) = (view.tasks.as_slice(), view.active.as_slice()) else {
                anyhow::bail!("Expected exactly one task and active run");
            };
            ensure!(task.title == "Work" && task.task_id == active.task_id);
            ensure!(!active.run_token.0.is_empty() && view.queue.is_empty());
            let request = match view.pending.as_slice() {
                [pending] if decision => {
                    ensure!(
                        pending.task_id == task.task_id
                            && pending.run_token == active.run_token
                            && pending.kind == hub_protocol::Decision::Approval
                            && !pending.request_id.is_empty()
                    );
                    Some(pending.request_id.clone())
                }
                [] if !decision => None,
                _ => anyhow::bail!("Unexpected decision state"),
            };
            match (active.run, view.results.as_slice()) {
                (Some(number), [attempt]) => {
                    ensure!(
                        number.get() == 1
                            && attempt.run == number
                            && attempt.task_id == task.task_id
                            && attempt.state == hub_protocol::RunState::Running
                    );
                }
                (None, []) => {}
                _ => anyhow::bail!("Unexpected attempt history"),
            }
            Ok((
                task.task_id.clone(),
                active.run_token.clone(),
                active.run,
                request,
            ))
        };
        session.connect(access(&selection))?;
        until(&|| session.state().phase == Phase::Ready)?;
        let initial = session.state().snapshot.context("No initial view")?;
        ensure!(initial.view.tasks.is_empty());
        fs::write(profile.join("subscribed"), [])?;
        until(&|| {
            session
                .state()
                .snapshot
                .is_some_and(|snapshot| !snapshot.view.tasks.is_empty())
        })?;
        let created = session.state().snapshot.context("Missing creation event")?;
        let [task] = created.view.tasks.as_slice() else {
            anyhow::bail!("Expected only the Desktop task");
        };
        ensure!(
            task.title == "Work",
            "Unexpected Desktop title {:?}",
            task.title
        );
        ensure!(created.view.active.is_empty(), "Already running");
        ensure!(created.view.results.is_empty(), "Attempt already present");
        ensure!(
            created.generation == initial.generation,
            "Subscription replaced"
        );
        ensure!(
            created.view.cursor.epoch == initial.view.cursor.epoch,
            "Owner changed"
        );
        ensure!(
            created.view.cursor.seq.0 > initial.view.cursor.seq.0,
            "Cursor did not advance"
        );
        fs::write(profile.join("created"), [])?;
        until(&|| {
            session.state().snapshot.is_some_and(|snapshot| {
                !snapshot.view.active.is_empty()
                    && !snapshot.view.results.is_empty()
                    && (!decision || !snapshot.view.pending.is_empty())
            })
        })?;
        let before = session.state().snapshot.context("Missing event")?;
        ensure!(
            before.generation == initial.generation
                && before.view.cursor.epoch == initial.view.cursor.epoch
                && before.view.cursor.seq.0 > created.view.cursor.seq.0
        );
        let expected = identity(&before)?;
        ensure!(expected.0 == task.task_id);
        if matches!(mode.as_str(), "crash" | "worker" | "timeout") {
            fs::write(profile.join("observed"), [])?;
            until(&|| session.state().snapshot.is_none())?;
            ensure!(!session.is_current(&before));
            fs::write(profile.join("cleared"), [])?;
            until(&|| profile.join("reopened").exists())?;
            until(&|| !session.has_binding())?;
            ensure!(session.state().snapshot.is_none());
            session.connect(access(&selection))?;
            wait(&session, Phase::Pending)?;
            fs::write(profile.join("requested"), [])?;
            until(&|| session.state().phase == Phase::Ready)?;
            let recovered = session.state().snapshot.context("Missing recovered view")?;
            let view = &recovered.view;
            let ([card], [attempt]) = (view.tasks.as_slice(), view.results.as_slice()) else {
                anyhow::bail!("Expected one recovered task and one attempt");
            };
            ensure!(
                recovered.generation > before.generation
                    && !session.is_current(&before)
                    && card.task_id == expected.0
                    && attempt.task_id == expected.0
                    && Some(attempt.run) == expected.2
                    && attempt.state == hub_protocol::RunState::Interrupted
                    && view.active.is_empty()
                    && view.pending.is_empty()
                    && view.queue.is_empty(),
                "Expected only the interrupted original attempt"
            );
            println!(
                "PASS stale view cleared and original attempt Interrupted after fresh consent"
            );
            return Ok(());
        }
        drop(session);
        fs::write(profile.join("observed"), [])?;
        until(&|| profile.join("reopened").exists())?;
        let mut session = Session::new(Endpoint::isolated("test", profile)?, selection.clone())?;
        session.connect(access(&selection))?;
        wait(&session, Phase::Pending)?;
        fs::write(profile.join("requested"), [])?;
        until(&|| session.state().phase == Phase::Ready)?;
        let after = session.state().snapshot.context("Missing restored view")?;
        ensure!(
            identity(&after)? == expected,
            "Task, run or decision changed"
        );
        println!(
            "PASS subscribed event and restored identity, attempt {:?}",
            expected.2
        );
        fs::write(profile.join("restored"), [])?;
        until(&|| {
            session.state().snapshot.is_some_and(|snapshot| {
                snapshot.view.pending.is_empty()
                    && snapshot.view.active.is_empty()
                    && snapshot
                        .view
                        .results
                        .iter()
                        .any(|attempt| attempt.state == hub_protocol::RunState::Completed)
            })
        })?;
        let completed = session.state().snapshot.context("Missing result event")?;
        let view = &completed.view;
        ensure!(
            completed.generation == after.generation
                && view.cursor.epoch == after.view.cursor.epoch
                && view.cursor.seq.0 > after.view.cursor.seq.0,
            "Expected a result on the restored subscription"
        );
        let ([card], [attempt]) = (view.tasks.as_slice(), view.results.as_slice()) else {
            anyhow::bail!("Expected only the Desktop task and its single attempt");
        };
        ensure!(
            view.project_id == after.view.project_id
                && view.pending.is_empty()
                && view.active.is_empty()
                && view.queue.is_empty()
                && card.task_id == expected.0
                && attempt.task_id == expected.0
                && Some(attempt.run) == expected.2
                && attempt.state == hub_protocol::RunState::Completed,
            "Expected the original attempt to finish without pending decisions or retries"
        );
        println!("PASS result event, cursor advanced, no pending or active run, one Completed");
        Ok(())
    }

    #[test]
    fn late_grant_cannot_replace_new_session() -> Result<()> {
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        let mut old = Server::hello(&listener)?;
        let request: Value = hub_protocol::read(&mut old.0)?;
        assert_eq!(request["method"], "access.request");
        session.connect(access(&selection))?;
        let mut current = Server::hello(&listener)?;
        current.grant(&selection.canonical_root, false, "current")?;
        wait(&session, Phase::Ready)?;
        let state = session.state().snapshot.context("snapshot")?;
        if let Err(error) = writeln!(
            old.0.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0","id":request["id"],"result":{"request_id":"old","state":"granted","actions":["tasks.read"],"project_id":"old","binding_id":"old"}})
        ) {
            ensure!(matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ));
        }
        assert!(session.is_current(&state));
        Ok(())
    }

    #[test]
    fn foreign_event_discards_binding_and_projection() -> Result<()> {
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "start")?;
        wait(&session, Phase::Ready)?;
        let mut next = view("start", 2);
        next["project_id"] = json!("B");
        writeln!(
            server.0.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0","method":"events.changed","params":next})
        )?;
        wait(&session, Phase::Revoked)?;
        assert!(session.state().snapshot.is_none() && !session.has_binding());
        Ok(())
    }

    #[test]
    fn retry_budget_requires_manual_reconnect() -> Result<()> {
        let (_home, endpoint, listener, selection) = stand()?;
        let mut session = Session::new(endpoint, selection.clone())?;
        session.connect(access(&selection))?;
        for attempt in 0..=4 {
            let started = Instant::now();
            let server = Server::hello(&listener)?;
            if attempt > 0 {
                assert!(started.elapsed() >= Duration::from_millis(200 << (attempt - 1)));
            }
            drop(server);
        }
        wait(&session, Phase::Failed)?;
        session.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "manual")?;
        wait(&session, Phase::Ready)
    }

    #[test]
    fn same_folder_name_different_project() -> Result<()> {
        let (home, endpoint, listener, selection) = stand()?;
        let neighbor = home.path().join("other/demo");
        fs::create_dir_all(&neighbor)?;
        let roots = [selection.canonical_root.clone(), neighbor.clone()];
        assert!(select("test", &roots, None).is_err());
        let other = select("test", &roots, Some(&neighbor))?;
        let mut first = Session::new(endpoint.clone(), selection.clone())?;
        let mut second = Session::new(endpoint, other.clone())?;
        assert!(second.connect(access(&selection)).is_err());
        let different = select("other", &roots, Some(&neighbor))?;
        assert!(second.connect(access(&different)).is_err());
        first.connect(access(&selection))?;
        let mut server = Server::hello(&listener)?;
        server.grant(&selection.canonical_root, false, "one")?;
        wait(&first, Phase::Ready)?;
        for (status, expected) in [
            ("desktop_required", Phase::DesktopRequired),
            ("expired", Phase::Expired),
            ("denied", Phase::Denied),
        ] {
            second.connect(access(&other))?;
            let mut other_server = Server::hello(&listener)?;
            let request = other_server.reply(
                "access.request",
                json!({"request_id":"b","state":status,"actions":[]}),
            )?;
            assert_eq!(request["root"], json!(neighbor));
            wait(&second, expected)?;
            assert!(second.state().snapshot.is_none());
            assert_eq!(first.state().phase, Phase::Ready);
        }
        Ok(())
    }
}
