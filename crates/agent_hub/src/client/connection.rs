use super::ssh::{Link, Location as Directory, Notify};
use crate::{
    Selection,
    discovery::Installation,
    policy::{Access, Channel},
    protocol,
};
use anyhow::{Context, Result, bail, ensure};
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use hub_client::local::Stream;
use hub_protocol::{Kind, Welcome};
#[cfg(target_os = "linux")]
use rustix::{
    net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType},
    process::geteuid,
};
#[cfg(target_os = "linux")]
use std::os::unix::{
    fs::{FileTypeExt, MetadataExt},
    net::UnixStream as Stream,
};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, TryLockError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "linux")]
use {
    crate::discovery::configure_isolated,
    std::{fs, process::Stdio},
};

#[cfg(any(target_os = "macos", windows))]
use super::ssh::Stream;

const POLL: Duration = Duration::from_millis(20);
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Default)]
pub enum Launch<'a> {
    #[default]
    AttachOnly,
    Explicit(&'a Installation),
    SavedConsent(&'a Installation),
}

#[derive(Clone)]
enum LocalOwner {
    Verified(String),
    // A legacy hello cannot prove that a new socket leads to the same owner.
    SingleChannel(Arc<AtomicBool>),
}

impl LocalOwner {
    #[cfg(any(test, not(target_os = "linux")))]
    fn require_profile(welcome: &Welcome, expected: &str) -> Result<()> {
        ensure!(
            hub_protocol::g08::local_profile(welcome) == Some(expected),
            Incompatible
        );
        Ok(())
    }
    fn from_welcome(welcome: &Welcome) -> Result<Self> {
        if let Some(id) = hub_protocol::g08::local_profile(welcome) {
            return Ok(Self::Verified(id.to_owned()));
        }
        ensure!(
            !welcome
                .capabilities
                .iter()
                .any(|name| name.starts_with("local.profile.")
                    || name.starts_with("remote.profile.")
                    || name == "remote"),
            Incompatible
        );
        Ok(Self::SingleChannel(Arc::default()))
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Verified(first), Self::Verified(second)) => first == second,
            (Self::SingleChannel(first), Self::SingleChannel(second)) => Arc::ptr_eq(first, second),
            _ => false,
        }
    }

    fn check(&self, welcome: &Welcome) -> Result<()> {
        let presented = Self::from_welcome(welcome)?;
        match (self, &presented) {
            (Self::SingleChannel(used), Self::SingleChannel(_)) => ensure!(
                !used.swap(true, Ordering::AcqRel),
                "Legacy channel cannot be rebound"
            ),
            _ => ensure!(self.same(&presented), "Hub profile changed"),
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Endpoint {
    owner: Option<LocalOwner>,
    profile: String,
    installed: Option<Installation>,
    home: PathBuf,
    directory: Directory,
    startup: Arc<Mutex<()>>,
    link: Option<Link>,
}

#[derive(Debug)]
pub(super) struct Incompatible;
impl std::fmt::Display for Incompatible {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Incompatible Agent Hub IPC version. Update Agent Hub or Ferron.")
    }
}
impl std::error::Error for Incompatible {}

#[derive(Debug)]
pub(super) struct ServiceAbsent;
impl std::fmt::Display for ServiceAbsent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Hub is not running")
    }
}
impl std::error::Error for ServiceAbsent {}

pub struct Connection {
    pub(super) client: hub_client::Client<Frames, Stream>,
    buffered: Arc<AtomicBool>,
    welcome: Welcome,
    pub(super) followup: Option<
        Box<(
            hub_protocol::context::FollowupPreview,
            hub_protocol::context::FollowupPlan,
        )>,
    >,
    events: Stream,
    _bridge: Option<Bridge>,
    pub(super) notify: Option<Notify>,
}

#[derive(Clone, Copy)]
enum Negotiation {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    Remote(bool),
    Current(bool),
    Read,
    Write,
    Git,
    Review(bool),
    Extension(&'static str),
    Office(Option<super::teams::Scope>),
    Automation,
}

struct Bridge(std::process::Child);
impl Drop for Bridge {
    fn drop(&mut self) {
        if let Err(error) = self.0.kill() {
            log::debug!("SSH bridge exit: {error}");
        }
        if let Err(error) = self.0.wait() {
            log::warn!("SSH bridge wait failed: {error}");
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeExecution {
    pub workspace: bool,
    pub shared: bool,
    pub isolated: bool,
    pub second_opinion: bool,
}

impl NativeExecution {
    pub fn from_welcome(welcome: &Welcome) -> Self {
        let has = |name: &str| welcome.capabilities.iter().any(|item| item == name);
        if !native_cards(welcome)
            || !["access.session", "context.confirm", "context.snapshot"]
                .into_iter()
                .all(has)
        {
            return Self::default();
        }
        let git = ["git.prepare", "git.context", "review.checkout"]
            .into_iter()
            .all(has);
        Self {
            workspace: has("execution.workspace"),
            shared: git && has("execution.shared"),
            isolated: git && has("execution.isolated"),
            second_opinion: has("handoff") && has("execution.second_opinion"),
        }
    }

    pub fn allows(&self, mode: Option<hub_protocol::git::Mode>) -> bool {
        match mode {
            None => self.workspace,
            Some(hub_protocol::git::Mode::Shared) => self.shared,
            Some(hub_protocol::git::Mode::Isolated) => self.isolated,
        }
    }
}

pub fn restricted_execution(welcome: &Welcome) -> bool {
    (!cfg!(target_os = "linux") && super::ssh::remote_profile(welcome).is_err())
        || (hub_protocol::g08::local_profile(welcome).is_some()
            && welcome.capabilities.iter().any(|name| {
                matches!(
                    name.as_str(),
                    "execution.workspace"
                        | "execution.shared"
                        | "execution.isolated"
                        | "execution.second_opinion"
                )
            }))
}

pub fn local_chat_supported(welcome: &Welcome, git: bool) -> bool {
    let has = |feature: &str| welcome.capabilities.iter().any(|name| name == feature);
    let platform = if restricted_execution(welcome) {
        !git && NativeExecution::from_welcome(welcome).workspace
            && has("acp.history")
            && has("acp.workspace")
    } else {
        cfg!(target_os = "linux")
    };
    platform
        && hub_protocol::g08::local_profile(welcome).is_some()
        && !welcome
            .capabilities
            .iter()
            .any(|name| name == "remote" || name.starts_with("remote.profile."))
        && super::git_preview::effective_context(welcome)
        && ["tasks.read", "tasks.write", "interactions", "acp"]
            .into_iter()
            .all(has)
        && (!git || has("git.prepare"))
}

pub fn summary_review(welcome: &Welcome) -> bool {
    native_cards(welcome)
        && [
            "access.session",
            "execution.workspace",
            "git.prepare",
            "git.context",
            "review",
            "review.checkout",
        ]
        .iter()
        .all(|required| welcome.capabilities.iter().any(|name| name == required))
}

fn native_cards(welcome: &Welcome) -> bool {
    welcome.version == "1.9"
        && hub_protocol::g08::local_profile(welcome).is_some()
        && ["tasks.read", "tasks.write", "agents.select", "context"]
            .iter()
            .all(|required| welcome.capabilities.iter().any(|name| name == required))
}

pub(super) fn uses_card_creation(welcome: &Welcome) -> bool {
    cards_only(welcome) || (restricted_execution(welcome) && native_cards(welcome))
}

pub fn cards_only(welcome: &Welcome) -> bool {
    let has = |name: &str| welcome.capabilities.iter().any(|item| item == name);
    hub_protocol::g08::local_profile(welcome).is_some()
        && ["tasks.read", "tasks.write", "agents.select", "context"]
            .into_iter()
            .all(has)
        && !["context.confirm", "context.snapshot", "git.prepare"]
            .into_iter()
            .any(has)
}

impl Connection {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[expect(
        clippy::disallowed_methods,
        reason = "The synchronous bridge owns both socket descriptors and reaps the std child on drop without converting to smol"
    )]
    pub(super) fn remote(
        mut command: std::process::Command,
        cancelled: Arc<AtomicBool>,
        write: bool,
    ) -> Result<Self> {
        #[cfg(windows)]
        let (bridge, client) = {
            let mut bridge = Bridge(
                command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            let client = super::ssh::bridge(&mut bridge.0)?;
            (bridge, client)
        };
        #[cfg(unix)]
        let (bridge, client) = {
            use std::os::fd::OwnedFd;
            let (client, peer) = std::os::unix::net::UnixStream::pair()?;
            #[cfg(any(target_os = "macos", windows))]
            let client = Stream::Bridge(client);
            let bridge = Bridge(
                command
                    .stdin(OwnedFd::from(peer.try_clone()?))
                    .stdout(OwnedFd::from(peer))
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            (bridge, client)
        };
        use std::process::Stdio;
        drop(command);
        let mut connection = Self::negotiate(
            client,
            cancelled,
            Instant::now() + TIMEOUT,
            Negotiation::Remote(write),
        )?;
        connection._bridge = Some(bridge);
        Ok(connection)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub(super) fn remote(_: std::process::Command, _: Arc<AtomicBool>, _: bool) -> Result<Self> {
        bail!(Incompatible)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn readable(&self) -> io::Result<bool> {
        if self.buffered.load(Ordering::Acquire) {
            return Ok(true);
        }
        self.events.readable(Duration::from_millis(50))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn readable(&self) -> io::Result<bool> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        // The socket may be empty when subscribe and the first event arrived in one read.
        if self.buffered.load(Ordering::Acquire) {
            return Ok(true);
        }
        let mut sockets = [PollFd::new(&self.events, PollFlags::IN)];
        Ok(poll(
            &mut sockets,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            }),
        )? != 0)
    }

    pub(super) fn request_extension_access(
        &mut self,
        query: hub_protocol::AccessRequest,
    ) -> Result<hub_protocol::Access, hub_client::Error> {
        // ACP binds the grant on a second channel.
        if self.welcome.version == "1.9"
            && self
                .welcome
                .capabilities
                .iter()
                .any(|name| name == "access.session")
            && !query.actions.iter().any(|name| name == "acp")
        {
            self.client.request_session(query)
        } else {
            self.client.call(query)
        }
    }

    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    pub fn configured_git(&self) -> bool {
        let native = NativeExecution::from_welcome(self.welcome());
        (!restricted_execution(self.welcome()) || native.shared || native.isolated)
            && self.configured_context()
            && ["git.prepare", "git.context"]
                .iter()
                .all(|cap| self.welcome.capabilities.iter().any(|item| item == cap))
    }

    pub fn configured_context(&self) -> bool {
        if restricted_execution(self.welcome()) {
            let native = NativeExecution::from_welcome(self.welcome());
            return native.workspace || native.shared || native.isolated;
        }
        matches!(self.welcome.version.as_str(), "1.6" | "1.7" | "1.8" | "1.9")
            && [
                "tasks.read",
                "tasks.write",
                "agents.select",
                "context",
                "context.confirm",
                "context.snapshot",
            ]
            .iter()
            .all(|cap| self.welcome.capabilities.iter().any(|name| name == cap))
    }

    pub(super) fn chat_owner(&self) -> Result<(u32, String)> {
        let profile =
            hub_protocol::g08::local_profile(self.welcome()).context("Missing owner profile")?;
        #[cfg(not(target_os = "linux"))]
        let pid = self.events.peer_pid();
        #[cfg(target_os = "linux")]
        let pid = u32::try_from(
            rustix::net::sockopt::socket_peercred(&self.events)?
                .pid
                .as_raw_nonzero()
                .get(),
        )?;
        ensure!(pid > 0, "Missing owner PID");
        Ok((pid, profile.to_owned()))
    }
    pub fn supports(&self, method: &str) -> bool {
        protocol::supports(method, &self.welcome.capabilities)
    }

    #[cfg(all(test, target_os = "linux"))]
    fn hello(stream: Stream, cancelled: Arc<AtomicBool>, deadline: Instant) -> Result<Self> {
        Self::negotiate(stream, cancelled, deadline, Negotiation::Read)
    }

    fn negotiate(
        stream: Stream,
        cancelled: Arc<AtomicBool>,
        deadline: Instant,
        mode: Negotiation,
    ) -> Result<Self> {
        #[cfg(target_os = "linux")]
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(POLL))?;
        stream.set_write_timeout(Some(POLL))?;
        let negotiated = Arc::new(AtomicBool::new(false));
        let reader = Reader {
            negotiated: negotiated.clone(),
            stream: stream.try_clone()?,
            cancelled: cancelled.clone(),
            deadline,
        };
        let events = stream.try_clone()?;
        let buffered = Arc::new(AtomicBool::new(false));
        let frames = Frames {
            inner: BufReader::new(reader),
            buffered: buffered.clone(),
            starting: true,
        };
        let mut client = hub_client::Client::new(frames, stream);
        check(&cancelled, deadline)?;
        let remote = match mode {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Negotiation::Remote(write) => Some(write),
            _ => None,
        };
        let write = remote.unwrap_or(!matches!(
            mode,
            Negotiation::Read
                | Negotiation::Current(false)
                | Negotiation::Office(None)
                | Negotiation::Automation
        ));
        let confirm = matches!(mode, Negotiation::Write)
            && cfg!(feature = "context-confirm-test")
            && std::env::var_os("FERRON_TEST_CONTEXT_CONFIRM").as_deref()
                == Some(std::ffi::OsStr::new("1"));
        let welcome = match mode {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Negotiation::Remote(_) => client.hello_remote(),
            Negotiation::Automation
            | Negotiation::Office(_)
            | Negotiation::Extension(_)
            | Negotiation::Current(_)
            | Negotiation::Review(_) => client.hello_g08(),
            Negotiation::Read => client.hello(),
            Negotiation::Write if confirm => client.hello_confirm(),
            Negotiation::Write => client.hello_context(),
            Negotiation::Git => client.hello_git_context(),
        }
        .map_err(|error| match error {
            hub_client::Error::Protocol(Kind::IncompatibleVersion)
            | hub_client::Error::Remote(hub_protocol::RpcError {
                data:
                    hub_protocol::ErrorData {
                        kind: Kind::IncompatibleVersion,
                        ..
                    },
                ..
            }) => anyhow::Error::new(Incompatible),
            hub_client::Error::Io(error) => anyhow::Error::new(error).context("Hub hello failed"),
            _ => anyhow::anyhow!("Invalid Hub hello response"),
        })?;
        check(&cancelled, deadline)?;
        ensure!(
            !welcome.app_version.trim().is_empty()
                && welcome.limits.frame_bytes > 0
                && welcome.limits.prompt_bytes > 0
                && welcome.limits.title_bytes > 0,
            "Invalid Hub limits"
        );
        if remote.is_some() {
            super::ssh::remote_profile(&welcome)?;
        } else {
            #[cfg(not(target_os = "linux"))]
            LocalOwner::require_profile(
                &welcome,
                &hub_client::local::expected_profile(&hub_client::local::data_dir()?)?,
            )?;
            LocalOwner::from_welcome(&welcome)?;
        }
        let compatible = match mode {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Negotiation::Remote(_) => true,
            Negotiation::Current(_) if uses_card_creation(&welcome) => true,
            Negotiation::Current(_) if !cfg!(target_os = "linux") => {
                !write
                    && welcome.version == "1.9"
                    && welcome.capabilities.iter().any(|name| name == "tasks.read")
            }
            Negotiation::Current(_) => {
                !write
                    || (matches!(welcome.version.as_str(), "1.6" | "1.7" | "1.8" | "1.9")
                        && [
                            "agents.select",
                            "tasks.read",
                            "tasks.write",
                            "context",
                            "context.confirm",
                            "context.snapshot",
                        ]
                        .iter()
                        .all(|cap| welcome.capabilities.iter().any(|name| name == cap)))
            }
            Negotiation::Office(scope) => scope.is_none_or(|scope| scope.supported(&welcome)),
            Negotiation::Extension(feature) if restricted_execution(&welcome) => {
                (feature == "handoff" && NativeExecution::from_welcome(&welcome).second_opinion)
                    || (feature == "acp" && local_chat_supported(&welcome, false))
            }
            Negotiation::Extension(feature) => {
                let has = |feature: &str| welcome.capabilities.iter().any(|name| name == feature);
                matches!(welcome.version.as_str(), "1.7" | "1.8" | "1.9")
                    && ["tasks.read", "tasks.write", feature].into_iter().all(has)
                    && (feature != "acp" || has("interactions"))
            }
            Negotiation::Read | Negotiation::Automation => true,
            Negotiation::Write => {
                matches!(welcome.version.as_str(), "1.1" | "1.2")
                    || confirm && welcome.version == "1.3"
            }
            Negotiation::Review(true) if restricted_execution(&welcome) => summary_review(&welcome),
            Negotiation::Review(true) => {
                matches!(welcome.version.as_str(), "1.6" | "1.7" | "1.8" | "1.9")
                    && ["review", "agents.select", "tasks.read", "git.prepare"]
                        .iter()
                        .all(|cap| welcome.capabilities.iter().any(|name| name == cap))
            }
            Negotiation::Review(false) => {
                matches!(welcome.version.as_str(), "1.6" | "1.7" | "1.8" | "1.9")
                    && [
                        "review",
                        "tasks.read",
                        "tasks.write",
                        "messages",
                        "interactions",
                        "git.prepare",
                        "git.context",
                        "context",
                        "context.confirm",
                        "context.snapshot",
                    ]
                    .iter()
                    .all(|capability| welcome.capabilities.iter().any(|name| name == capability))
            }
            Negotiation::Git => {
                matches!(welcome.version.as_str(), "1.4" | "1.5")
                    && ["tasks.read", "git.prepare"].iter().all(|capability| {
                        welcome.capabilities.iter().any(|name| name == capability)
                    })
            }
        };
        if write
            && (!compatible
                || !welcome
                    .capabilities
                    .iter()
                    .any(|name| name == "tasks.write"))
        {
            return Err(Incompatible.into());
        }
        negotiated.store(true, Ordering::Release);
        Ok(Self {
            client,
            buffered,
            events,
            followup: None,
            _bridge: None,
            notify: None,
            welcome,
        })
    }
}

pub(super) struct Frames {
    inner: BufReader<Reader>,
    buffered: Arc<AtomicBool>,
    starting: bool,
}

impl Read for Frames {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let size = self.fill_buf()?.read(data)?;
        self.consume(size);
        Ok(size)
    }
}

impl BufRead for Frames {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let reader = self.inner.get_mut();
        if self.starting && reader.negotiated.load(Ordering::Acquire) {
            reader.deadline = Instant::now() + TIMEOUT;
        }
        check(&reader.cancelled, reader.deadline)?;
        self.inner.fill_buf()
    }
    fn consume(&mut self, size: usize) {
        if size != 0 {
            self.starting = self.inner.buffer().get(size - 1) == Some(&b'\n');
        }
        self.inner.consume(size);
        self.buffered
            .store(!self.inner.buffer().is_empty(), Ordering::Release);
    }
}

// A per-read socket timeout alone allows a slow peer to extend a frame indefinitely.
struct Reader {
    negotiated: Arc<AtomicBool>,
    stream: Stream,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
}

impl Read for Reader {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let deadline = self.deadline;
        loop {
            check(&self.cancelled, deadline)?;
            self.stream.set_read_timeout(Some(
                POLL.min(deadline.saturating_duration_since(Instant::now())),
            ))?;
            match self.stream.read(data) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

fn check(cancelled: &AtomicBool, deadline: Instant) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::other("Cancelled"));
    }
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

impl Endpoint {
    /// The stand has its own home. Hub's bootstrap owner.sock is not a JSON-RPC endpoint.
    pub fn isolated(profile: &str, home: &Path) -> Result<Self> {
        Self::new(profile, home, None)
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) fn remote(link: Link) -> Self {
        let profile = link.identity();
        let home = PathBuf::from(&profile);
        Self {
            owner: None,
            directory: Directory::Host(home.clone(), profile.clone()),
            home,
            profile,
            installed: None,
            link: Some(link),
            startup: Default::default(),
        }
    }
    pub fn profile_path(&self) -> &Path {
        &self.home
    }
    pub fn is_remote(&self) -> bool {
        self.link.is_some()
    }
    pub(super) fn guard(&self, path: &Path) -> Result<Directory> {
        if let Some(link) = &self.link {
            link.validate()?;
            ensure!(path == link.selection.canonical_root, "Wrong SSH project");
            Ok(Directory::Host(path.into(), link.identity()))
        } else {
            Directory::capture(path)
        }
    }
    pub(super) fn profile_guard(&self, home: &Path) -> Result<Directory> {
        if self.is_remote() {
            ensure!(self.home == home, "Wrong SSH profile");
            Ok(self.directory.clone())
        } else {
            ensure!(
                Self::working_profile().as_deref() == Some(home),
                "Wrong profile"
            );
            Directory::capture(home)
        }
    }
    pub fn is_working(&self) -> bool {
        self.is_remote() || self.installed.is_some()
    }
    #[cfg(not(target_os = "linux"))]
    pub fn working_profile() -> Option<PathBuf> {
        hub_client::local::data_dir()
            .ok()
            .filter(|path| path.is_absolute())
    }

    #[cfg(target_os = "linux")]
    pub fn working_profile() -> Option<PathBuf> {
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".local/share")))?;
        data.is_absolute().then(|| data.join("agent-hub"))
    }

    pub fn prepare_profile() -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        hub_client::local::prepare_profile()?;
        Ok(())
    }

    pub fn working(installation: Installation) -> Result<Self> {
        let path = Self::working_profile().context("Hub profile unavailable")?;

        Self::new(
            path.to_str().context("Invalid profile")?,
            &path,
            Some(installation),
        )
    }

    fn new(profile: &str, home: &Path, installed: Option<Installation>) -> Result<Self> {
        static STARTUPS: Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>> = Mutex::new(BTreeMap::new());
        let directory = Directory::capture(home)?;
        let startup = {
            let mut profiles = STARTUPS
                .lock()
                .map_err(|_| anyhow::anyhow!("Hub startup interrupted"))?;
            profiles.retain(|_, guard| guard.strong_count() > 0);
            let guard = profiles.entry(home.to_owned()).or_default();
            if let Some(active) = guard.upgrade() {
                active
            } else {
                let active = Arc::new(Mutex::new(()));
                *guard = Arc::downgrade(&active);
                active
            }
        };
        let endpoint = Self {
            owner: None,
            installed,
            profile: profile.to_owned(),
            home: home.to_owned(),
            directory,
            startup,
            link: None,
        };
        endpoint.validate()?;
        Ok(endpoint)
    }

    pub(super) fn pin_local(mut self, welcome: &Welcome) -> Result<Self> {
        ensure!(
            !self.is_remote() && self.owner.is_none(),
            "Unexpected endpoint"
        );
        self.owner = Some(LocalOwner::from_welcome(welcome)?);
        Ok(self)
    }
    pub fn same_profile(&self, other: &Self) -> bool {
        self.profile == other.profile
            && self.directory.same_directory(&other.directory)
            && match (&self.owner, &other.owner) {
                (Some(left), Some(right)) => left.same(right),
                (None, None) => {
                    self.is_remote() && other.is_remote()
                        || !self.is_working() && !other.is_working()
                }
                _ => false,
            }
    }
    fn separate(&self, stream: Stream, deadline: Instant, mode: Negotiation) -> Result<Connection> {
        let connection = Connection::negotiate(stream, Arc::default(), deadline, mode)?;
        if let Some(owner) = &self.owner {
            owner.check(connection.welcome())?;
        } else {
            ensure!(!self.is_working(), "Missing main Hub subscription");
        }
        Ok(connection)
    }
    pub(super) fn validate(&self) -> Result<()> {
        if let Some(link) = &self.link {
            return link.validate();
        }
        #[cfg(not(target_os = "linux"))]
        {
            ensure!(
                self.installed.is_some()
                    && self.directory.matches(&self.home)
                    && Self::working_profile().as_ref() == Some(&self.home),
                "Hub profile changed"
            );
            hub_client::local::check_private_directory(&self.home)?;
            if let Some(LocalOwner::Verified(profile)) = &self.owner {
                ensure!(
                    *profile == hub_client::local::expected_profile(&self.home)?,
                    "Hub profile changed"
                );
            }
            self.installed
                .as_ref()
                .context("Hub unavailable")?
                .verify()?;
        }
        #[cfg(target_os = "linux")]
        {
            let metadata = fs::symlink_metadata(&self.home)?;
            ensure!(
                self.directory.matches(&self.home)
                    && metadata.is_dir()
                    && metadata.uid() == geteuid().as_raw()
                    && if self.installed.is_some() {
                        self.home.canonicalize()? == self.home && metadata.mode() & 0o002 == 0
                    } else {
                        metadata.mode() & 0o7777 == 0o700
                    },
                "Unsafe Hub profile directory"
            );
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn socket(&self) -> PathBuf {
        if self.installed.is_some() {
            self.home.join("run/ferron.sock")
        } else {
            self.home.join("data/agent-hub/run/ferron.sock")
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn attach(&self) -> Result<Option<Stream>> {
        self.validate()?;
        let program = self.installed.as_ref().context("Missing Hub executable")?;
        program.verify()?;
        let Some(stream) =
            hub_client::local::connect_verified(&self.home, program.path(), TIMEOUT)?
        else {
            return Ok(None);
        };
        program.verify()?;
        self.validate()?;
        #[cfg(any(target_os = "macos", windows))]
        let stream = Stream::Local(stream);
        Ok(Some(stream))
    }

    #[cfg(target_os = "linux")]
    fn attach(&self) -> Result<Option<Stream>> {
        ensure!(!self.is_remote(), "Local sockets disabled");
        self.validate()?;
        let path = self.socket();
        let runtime = path.parent().context("Missing Hub runtime")?;
        let components = [
            self.home.join("data"),
            self.home.join("data/agent-hub"),
            runtime.to_owned(),
        ];
        for component in components
            .into_iter()
            .skip(if self.installed.is_some() { 2 } else { 0 })
        {
            let metadata = match fs::symlink_metadata(&component) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            ensure!(
                metadata.is_dir()
                    && metadata.uid() == geteuid().as_raw()
                    && (component != runtime || metadata.mode() & 0o7777 == 0o700),
                "Unsafe Hub runtime directory"
            );
        }
        let directory = Directory::capture(runtime)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.file_type().is_socket()
                && metadata.uid() == geteuid().as_raw()
                && metadata.mode() & 0o7777 == 0o600,
            "Unsafe Hub socket"
        );
        let socket = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
            None,
        )?;
        let address = SocketAddrUnix::new(path.as_path())?;
        match net::connect(&socket, &address) {
            Ok(()) => {}
            Err(rustix::io::Errno::CONNREFUSED | rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let credentials = net::sockopt::socket_peercred(&socket)?;
        ensure!(credentials.uid == geteuid(), "Unexpected Hub peer");
        if let Some(program) = &self.installed {
            let pid = credentials.pid.as_raw_nonzero().get();
            ensure!(
                same_file::is_same_file(format!("/proc/{pid}/exe"), program.path())?,
                "Unexpected Hub executable"
            );
            ensure!(
                Self::owner_pid(program, Instant::now() + TIMEOUT, &AtomicBool::new(false))? == pid,
                "Unexpected Hub service"
            );
        }
        self.validate()?;
        let current = fs::symlink_metadata(&path)?;
        ensure!(
            directory.matches(runtime)
                && current.dev() == metadata.dev()
                && current.ino() == metadata.ino()
                && current.mode() == metadata.mode()
                && current.uid() == metadata.uid(),
            "Hub socket changed"
        );
        Ok(Some(Stream::from(socket)))
    }

    fn owner_pid(program: &Installation, deadline: Instant, cancelled: &AtomicBool) -> Result<i32> {
        let (status, bytes) = program.run("--start-service", deadline, cancelled, None)?;
        ensure!(status.success(), "Hub service unavailable");
        let pid = std::str::from_utf8(&bytes)?.trim().parse::<i32>()?;
        ensure!(pid > 0, "Invalid owner PID");
        Ok(pid)
    }

    fn check_access(&self, access: &Access, selection: &Selection) -> Result<()> {
        ensure!(
            !self.is_remote()
                && access.permits(selection, Channel::Hub)
                && selection.machine == "local"
                && selection.profile == self.profile,
            "Hub access denied"
        );
        self.validate()
    }

    pub fn open_desktop(
        &self,
        access: &Access,
        selection: &Selection,
        installation: &Installation,
        cancelled: &AtomicBool,
    ) -> Result<()> {
        self.check_access(access, selection)?;
        let deadline = Instant::now() + TIMEOUT;
        let capabilities = installation.probe_in(
            cancelled,
            self.installed.is_none().then_some(self.home.as_path()),
            deadline,
        )?;
        ensure!(capabilities.desktop_open, "Desktop unavailable");
        self.check_access(access, selection)?;
        let (status, _) = installation.run(
            "--open-desktop",
            deadline,
            cancelled,
            self.installed.is_none().then_some(self.home.as_path()),
        )?;
        ensure!(status.success(), "Desktop unavailable");
        Ok(())
    }

    /// H02.2 supports owner bootstrap only. Its PID does not imply a successful IPC hello.
    #[cfg(target_os = "linux")]
    pub fn start_isolated_owner(
        &self,
        access: &Access,
        selection: &Selection,
        launch: Launch<'_>,
        cancelled: &AtomicBool,
    ) -> Result<u32> {
        let deadline = Instant::now() + TIMEOUT;
        self.check_access(access, selection)?;
        check(cancelled, deadline)?;
        let installation = match launch {
            Launch::AttachOnly => bail!("Hub startup requires consent"),
            Launch::Explicit(installation) | Launch::SavedConsent(installation) => installation,
        };
        ensure!(self.installed.is_none(), "Isolated profile required");
        let report = installation.probe_in(cancelled, Some(&self.home), deadline)?;
        ensure!(
            report.isolated_owner,
            "Hub does not support isolated startup"
        );
        self.validate()?;
        let (status, bytes) =
            installation.run("--start-service", deadline, cancelled, Some(&self.home))?;
        ensure!(
            status.success() && !cancelled.load(Ordering::Acquire),
            "Hub startup failed or cancelled"
        );
        let pid = std::str::from_utf8(&bytes)?.trim().parse::<u32>()?;
        self.validate()?;
        let socket = self.home.join("data/agent-hub/run/owner.sock");
        let directory = socket.parent().context("Missing Hub runtime directory")?;
        let parent = fs::symlink_metadata(directory)?;
        ensure!(
            directory.canonicalize()? == directory
                && parent.is_dir()
                && parent.uid() == geteuid().as_raw()
                && parent.mode() & 0o7777 == 0o700,
            "Unsafe Hub runtime directory"
        );
        let metadata = fs::symlink_metadata(socket)?;
        ensure!(
            metadata.file_type().is_socket()
                && metadata.uid() == geteuid().as_raw()
                && metadata.mode() & 0o7777 == 0o600,
            "Unsafe Hub socket"
        );
        ensure!(
            pid > 0 && same_file::is_same_file(format!("/proc/{pid}/exe"), installation.path())?,
            "Unexpected Hub owner"
        );
        check(cancelled, deadline)?;
        Ok(pid)
    }

    /// Blocking. Call on the background executor with the window's revocation token.
    pub fn connect(
        &self,
        access: &Access,
        selection: &Selection,
        launch: Launch<'_>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Connection> {
        self.connect_mode(access, selection, launch, cancelled, false)
    }

    pub(super) fn automation(&self) -> Result<Connection> {
        if let Some(link) = &self.link {
            return link.open(false);
        }
        ensure!(self.is_working(), "Working profile required");
        let deadline = Instant::now() + TIMEOUT;
        self.separate(
            self.attach()?.context("Hub unavailable")?,
            deadline,
            Negotiation::Automation,
        )
    }
    pub(super) fn office(&self, scope: Option<super::teams::Scope>) -> Result<Connection> {
        if let Some(link) = &self.link {
            let connection = link.open(scope.is_some())?;
            ensure!(
                scope.is_none_or(|s| s.supported(connection.welcome())),
                Incompatible
            );
            return Ok(connection);
        }
        ensure!(self.is_working(), "Working profile required");
        let deadline = Instant::now() + TIMEOUT;
        self.separate(
            self.attach()?.context("Hub unavailable")?,
            deadline,
            Negotiation::Office(scope),
        )
    }

    pub(super) fn extension(&self, feature: &'static str) -> Result<Connection> {
        if let Some(link) = &self.link {
            ensure!(matches!(feature, "handoff" | "templates"), Incompatible);
            let connection = link.open(true)?;
            ensure!(
                connection
                    .welcome()
                    .capabilities
                    .iter()
                    .any(|name| name == feature),
                Incompatible
            );
            return Ok(connection);
        }
        ensure!(self.is_working(), "Working profile required");
        let deadline = Instant::now() + TIMEOUT;
        self.separate(
            self.attach()?.context("Hub unavailable")?,
            deadline,
            Negotiation::Extension(feature),
        )
    }

    pub(super) fn installation(&self) -> Result<Installation> {
        self.installed.clone().context("Missing Hub installation")
    }

    pub(super) fn connect_review(&self) -> Result<Connection> {
        if let Some(link) = &self.link {
            let connection = link.open(true)?;
            ensure!(
                [
                    "review",
                    "agents.select",
                    "tasks.read",
                    "tasks.write",
                    "git.prepare"
                ]
                .iter()
                .all(|cap| connection
                    .welcome()
                    .capabilities
                    .iter()
                    .any(|name| name == cap)),
                Incompatible
            );
            return Ok(connection);
        }
        let deadline = Instant::now() + TIMEOUT;
        let stream = self.attach()?.context("Review owner unavailable")?;
        self.separate(stream, deadline, Negotiation::Review(self.is_working()))
    }

    pub(super) fn connect_configured(&self) -> Result<Connection> {
        if let Some(link) = &self.link {
            let connection = link.open(true)?;
            ensure!(connection.configured_context(), Incompatible);
            return Ok(connection);
        }
        ensure!(self.is_working(), "Working profile required");
        let deadline = Instant::now() + TIMEOUT;
        let stream = self.attach()?.context("Hub unavailable")?;
        let connection = self.separate(stream, deadline, Negotiation::Current(true))?;
        ensure!(connection.configured_context(), Incompatible);
        Ok(connection)
    }

    pub(super) fn connect_git_test(&self) -> Result<Connection> {
        let deadline = Instant::now() + TIMEOUT;
        ensure!(
            self.home.join("git-stand").is_file(),
            "Missing Git fixture marker"
        );
        let stream = self.attach()?.context("Test owner unavailable")?;
        Connection::negotiate(stream, Arc::default(), deadline, Negotiation::Git)
    }

    pub(super) fn connect_mode(
        &self,
        access: &Access,
        selection: &Selection,
        launch: Launch<'_>,
        cancelled: Arc<AtomicBool>,
        write: bool,
    ) -> Result<Connection> {
        let deadline = Instant::now() + TIMEOUT;
        self.check_access(access, selection)?;
        let mode = if self.is_working() {
            Negotiation::Current(write)
        } else if write {
            Negotiation::Write
        } else {
            Negotiation::Read
        };
        check(&cancelled, deadline)?;
        if let Some(stream) = self.attach()? {
            return Connection::negotiate(stream, cancelled, deadline, mode);
        }
        let installation = match launch {
            Launch::AttachOnly if !cfg!(target_os = "linux") => bail!(ServiceAbsent),
            Launch::AttachOnly => bail!("Hub is not running"),
            Launch::Explicit(installation) | Launch::SavedConsent(installation) => installation,
        };
        let guard = loop {
            check(&cancelled, deadline)?;
            match self.startup.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::WouldBlock) => {
                    thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())))
                }
                Err(TryLockError::Poisoned(_)) => bail!("Hub startup interrupted"),
            }
        };
        if let Some(stream) = self.attach()? {
            drop(guard);
            return Connection::negotiate(stream, cancelled, deadline, mode);
        }
        ensure!(
            installation
                .probe_in(
                    &cancelled,
                    self.installed.is_none().then_some(self.home.as_path()),
                    deadline
                )?
                .service,
            Incompatible
        );
        check(&cancelled, deadline)?;
        if let Some(stream) = self.attach()? {
            drop(guard);
            return Connection::negotiate(stream, cancelled, deadline, mode);
        }
        #[cfg(target_os = "linux")]
        self.launch(installation, &cancelled, deadline)?;
        #[cfg(not(target_os = "linux"))]
        let expected = {
            ensure!(
                self.installed.as_ref() == Some(installation),
                "Hub installation changed"
            );
            Self::owner_pid(installation, deadline, &cancelled)?
        };
        // A losing launcher may exit before the other process publishes its socket.
        loop {
            check(&cancelled, deadline)?;
            if let Some(stream) = self.attach()? {
                #[cfg(not(target_os = "linux"))]
                ensure!(
                    stream.peer_pid() == u32::try_from(expected)?,
                    "Unexpected Hub service"
                );
                drop(guard);
                return Connection::negotiate(stream, cancelled, deadline, mode);
            }
            thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "The background launcher reaps its child independently of the connection lifetime"
    )]
    fn launch(
        &self,
        installation: &Installation,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> Result<()> {
        if let Some(program) = &self.installed {
            ensure!(program == installation, "Hub installation changed");
            Self::owner_pid(program, deadline, cancelled)?;
            return Ok(());
        }
        let mut command = installation.command()?;
        configure_isolated(&mut command, &self.home);
        command
            .arg("--service")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        check(cancelled, deadline)?;
        let mut child = command.spawn().context("Hub service launch failed")?;
        thread::Builder::new().spawn(move || {
            if let Err(error) = child.wait() {
                eprintln!("Hub service wait failed: {error}");
            }
        })?;
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{discovery::discover, policy::Consent};
    use std::{
        io::Write,
        os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener,
        },
    };
    use tempfile::TempDir;

    const HELLO: &str = include_str!("../../../../ferron/tests/fixtures/agent-hub/v1/hello.jsonl");

    fn stand() -> Result<(TempDir, Endpoint, Access, Selection)> {
        let home = tempfile::tempdir()?;
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700))?;
        let endpoint = Endpoint::isolated("test", home.path())?;
        let selection = Selection {
            profile: "test".into(),
            machine: "local".into(),
            canonical_root: home.path().join("private"),
        };
        let access = Access {
            user_enabled: true,
            trusted: true,
            local: true,
            consent: Some(Consent {
                selection: selection.clone(),
                channel: Channel::Hub,
            }),
            ..Access::default()
        };
        Ok((home, endpoint, access, selection))
    }

    #[test]
    fn ssh_rejects_mixed_uppercase_and_ambiguous_profiles_before_binding() -> Result<()> {
        for additional in ["mixed", "uppercase", "duplicate", "acp", "valid"] {
            let (socket, mut peer) = Stream::pair()?;
            let mut hello = super::super::git_preview::working_hello();
            hello.capabilities.retain(|name| {
                !name.starts_with("acp")
                    && !name.starts_with("local.profile.")
                    && name != "messages"
            });
            hello.capabilities.push("remote".into());
            hello.capabilities.push(format!(
                "remote.profile.{}",
                if additional == "uppercase" { "A" } else { "a" }.repeat(64)
            ));
            match additional {
                "mixed" => hello
                    .capabilities
                    .push(format!("local.profile.{}", "b".repeat(64))),
                "duplicate" => hello
                    .capabilities
                    .push(format!("remote.profile.{}", "b".repeat(64))),
                "acp" => hello.capabilities.push("acp".into()),
                _ => {}
            }
            let response = serde_json::json!({"jsonrpc":"2.0","id":"1","result":hello});
            writeln!(peer, "{response}")?;
            let result = Connection::negotiate(
                socket,
                Arc::default(),
                Instant::now() + TIMEOUT,
                Negotiation::Remote(true),
            );
            assert_eq!(result.is_ok(), additional == "valid", "{additional}");
            drop(result);
            let mut requests = String::new();
            peer.read_to_string(&mut requests)?;
            let single: serde_json::Value = serde_json::from_str(&requests)?;
            assert_eq!(single["method"], "system.hello");
            assert_eq!(single["params"]["client"], "ferron-remote");
        }
        Ok(())
    }

    #[test]
    fn native_acp_requires_workspace_history_and_a_single_local_owner() {
        let mut hello = super::super::git_preview::working_hello();
        hello
            .capabilities
            .extend(["execution.workspace".to_owned(), "acp.workspace".to_owned()]);
        assert!(local_chat_supported(&hello, false));
        assert!(!local_chat_supported(&hello, true));
        for removed in [
            "acp",
            "acp.workspace",
            "acp.history",
            "context.effective",
            "interactions",
            "tasks.write",
            "access.session",
        ] {
            let mut other = hello.clone();
            other.capabilities.retain(|name| name != removed);
            assert!(!local_chat_supported(&other, false), "{removed}");
        }
        hello.capabilities.push("remote".into());
        assert!(!local_chat_supported(&hello, false));
    }
    #[test]
    fn acp_requires_a_local_effective_owner_and_exact_capabilities() {
        let hello = super::super::git_preview::working_hello();
        assert!(local_chat_supported(&hello, true));
        for absent in [
            "tasks.read",
            "tasks.write",
            "acp",
            "interactions",
            "context.effective",
            "git.prepare",
        ] {
            let mut other = hello.clone();
            other.capabilities.retain(|name| name != absent);
            assert!(!local_chat_supported(&other, true));
            assert_eq!(local_chat_supported(&other, false), absent == "git.prepare");
        }
        for conflict in ["remote", "remote.profile.fake", "execution.workspace"] {
            let mut other = hello.clone();
            other.capabilities.push(conflict.into());
            assert!(!local_chat_supported(&other, false));
        }
    }

    #[test]
    fn protected_linux_checkout_keeps_full_routes() -> Result<()> {
        let frame: serde_json::Value = serde_json::from_str(&reply()?)?;
        let mut hello: Welcome = serde_json::from_value(frame["result"].clone())?;
        hello.version = "1.9".into();
        hello.capabilities = vec![format!("local.profile.{}", "a".repeat(64))];
        hello.capabilities.extend(
            [
                "tasks.read",
                "tasks.write",
                "interactions",
                "acp",
                "agents.select",
                "git.prepare",
                "git.context",
                "context",
                "context.confirm",
                "context.snapshot",
                "context.effective",
                "context.isolated.source_readonly",
                "execution.isolated.source_readonly",
                "execution.future",
            ]
            .map(String::from),
        );
        assert!(!restricted_execution(&hello));
        assert!(!uses_card_creation(&hello));
        for mode in [
            "execution.workspace",
            "execution.shared",
            "execution.isolated",
            "execution.second_opinion",
        ] {
            let mut native = hello.clone();
            native.capabilities.push(mode.into());
            assert!(restricted_execution(&native));
        }
        Ok(())
    }

    #[test]
    fn separate_channels_reject_another_config_before_disclosing_operations() -> Result<()> {
        let (_home, endpoint, _, _) = stand()?;
        let welcome = |profile: Option<char>| -> Result<Welcome> {
            let frame: serde_json::Value = serde_json::from_str(&reply()?)?;
            let mut hello: Welcome = serde_json::from_value(frame["result"].clone())?;
            hello.version = "1.9".into();
            hello.capabilities = vec![
                "tasks.read",
                "tasks.write",
                "interactions",
                "agents.select",
                "context",
                "context.confirm",
                "context.snapshot",
                "git.prepare",
                "review",
                "templates",
                "handoff",
                "teams",
                "repositories",
                "automation.read",
                "automation.publish",
            ]
            .into_iter()
            .map(String::from)
            .collect();
            if let Some(letter) = profile {
                hello
                    .capabilities
                    .push(format!("local.profile.{}", letter.to_string().repeat(64)));
            }
            Ok(hello)
        };
        let expected = format!("local.profile.{}", "a".repeat(64));
        LocalOwner::require_profile(&welcome(Some('a'))?, &expected)?;
        for profile in [None, Some('b')] {
            assert!(LocalOwner::require_profile(&welcome(profile)?, &expected).is_err());
        }
        let mut restricted = welcome(Some('a'))?;
        restricted
            .capabilities
            .retain(|name| name.starts_with("local.profile."));
        restricted
            .capabilities
            .extend(["tasks.read", "tasks.write", "context", "agents.select"].map(String::from));
        assert!(cards_only(&restricted));
        let mut launch = restricted.clone();
        let all = [
            "access.session",
            "context.confirm",
            "context.snapshot",
            "git.prepare",
            "git.context",
            "review.checkout",
            "handoff",
            "execution.workspace",
            "execution.shared",
            "execution.isolated",
            "execution.second_opinion",
        ];
        launch.capabilities.extend(all.map(String::from));
        let mut reader = launch.clone();
        assert!(!summary_review(&reader));
        reader.capabilities.push("review".into());
        assert!(summary_review(&reader));
        reader
            .capabilities
            .retain(|name| !matches!(name.as_str(), "execution.shared" | "execution.isolated"));
        assert!(summary_review(&reader));
        let mut no_tools = reader.clone();
        no_tools.capabilities.retain(|name| name != "git.context");
        assert!(!summary_review(&no_tools));
        assert!(NativeExecution::from_welcome(&no_tools).workspace);
        for required in [
            "tasks.read",
            "tasks.write",
            "access.session",
            "execution.workspace",
            "git.context",
            "git.prepare",
            "review.checkout",
            "review",
        ] {
            let mut denied = reader.clone();
            denied.capabilities.retain(|name| name != required);
            assert!(!summary_review(&denied));
        }
        assert_eq!(
            NativeExecution::from_welcome(&restricted),
            NativeExecution::default()
        );
        for omitted in all {
            let mut reduced = launch.clone();
            reduced.capabilities.retain(|name| name != omitted);
            let modes = NativeExecution::from_welcome(&reduced);
            let common = !matches!(
                omitted,
                "access.session" | "context.confirm" | "context.snapshot"
            );
            let git =
                common && !matches!(omitted, "git.prepare" | "git.context" | "review.checkout");
            assert_eq!(modes.workspace, common && omitted != "execution.workspace");
            assert_eq!(modes.shared, git && omitted != "execution.shared");
            assert_eq!(modes.isolated, git && omitted != "execution.isolated");
            assert_eq!(
                modes.second_opinion,
                common && !matches!(omitted, "handoff" | "execution.second_opinion")
            );
        }
        launch
            .capabilities
            .retain(|name| !name.starts_with("local.profile."));
        assert_eq!(
            NativeExecution::from_welcome(&launch),
            NativeExecution::default()
        );
        for cap in [
            "context.confirm",
            "context.snapshot",
            "git.prepare",
            "remote",
        ] {
            let mut other = restricted.clone();
            other.capabilities.push(cap.into());
            assert!(!cards_only(&other));
        }
        restricted.version = "1.8".into();
        assert!(!cards_only(&restricted));
        let mut ambiguous = welcome(Some('a'))?;
        ambiguous.capabilities.push(expected.clone());
        assert!(LocalOwner::require_profile(&ambiguous, &expected).is_err());
        let first = endpoint.clone().pin_local(&welcome(Some('a'))?)?;
        let second = endpoint.clone().pin_local(&welcome(Some('b'))?)?;
        let legacy = endpoint.clone().pin_local(&welcome(None)?)?;
        assert!(first.same_profile(&endpoint.clone().pin_local(&welcome(Some('a'))?)?));
        assert!(!first.same_profile(&second));
        assert!(!second.same_profile(&first));
        assert!(!first.same_profile(&legacy));
        assert!(!legacy.same_profile(&endpoint.pin_local(&welcome(None)?)?));
        let check = |pinned: &Endpoint,
                     announced: Option<char>,
                     mode: Negotiation,
                     allowed: bool|
         -> Result<()> {
            let (socket, mut peer) = Stream::pair()?;
            let hello = welcome(announced)?;
            let server = thread::spawn(move || -> Result<()> {
                peer.set_read_timeout(Some(TIMEOUT))?;
                let mut reader = BufReader::new(peer.try_clone()?);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                let request: serde_json::Value = serde_json::from_str(&line)?;
                assert_eq!(request["method"], "system.hello");
                let response =
                    serde_json::json!({"jsonrpc":"2.0","id":request["id"],"result":hello});
                writeln!(peer, "{response}")?;
                line.clear();
                assert_eq!(reader.read_line(&mut line)?, 0);
                Ok(())
            });
            let result = pinned.separate(socket, Instant::now() + TIMEOUT, mode);
            assert_eq!(result.is_ok(), allowed);
            drop(result);
            server
                .join()
                .map_err(|_| anyhow::anyhow!("Synthetic owner failed"))?
        };
        for mode in [
            Negotiation::Automation,
            Negotiation::Office(None),
            Negotiation::Extension("templates"),
            Negotiation::Extension("handoff"),
            Negotiation::Current(true),
            Negotiation::Review(true),
        ] {
            check(&first, Some('b'), mode, false)?;
            check(&second, Some('a'), mode, false)?;
            check(&first, None, mode, false)?;
            check(&first, Some('a'), mode, true)?;
        }
        check(&legacy, Some('b'), Negotiation::Automation, false)?;
        check(&legacy, None, Negotiation::Automation, true)?;
        check(&legacy, None, Negotiation::Automation, false)?;
        Ok(())
    }

    #[test]
    fn remote_never_falls_back_local() -> Result<()> {
        let (_home, endpoint, mut access, mut selection) = stand()?;
        for machine in ["ssh://user@a:2221", "ssh://user@b:2222"] {
            selection.machine = machine.into();
            access.consent = Some(Consent {
                selection: selection.clone(),
                channel: Channel::Hub,
            });
            for write in [false, true] {
                let error = endpoint
                    .connect_mode(
                        &access,
                        &selection,
                        Launch::AttachOnly,
                        Arc::default(),
                        write,
                    )
                    .err()
                    .context("A remote selection reached the local Hub")?;
                assert_eq!(error.to_string(), "Hub access denied");
            }
        }
        Ok(())
    }

    #[test]
    fn ordinary_endpoint_rejects_an_unrelated_same_uid_listener() -> Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path().join("agent-hub");
        fs::create_dir_all(root.join("run"))?;
        fs::set_permissions(root.join("run"), fs::Permissions::from_mode(0o700))?;
        let endpoint = Endpoint::new("working", &root, Some(installation(home.path())?))?;
        assert_eq!(endpoint.socket(), root.join("run/ferron.sock"));
        let _listener = UnixListener::bind(endpoint.socket())?;
        fs::set_permissions(endpoint.socket(), fs::Permissions::from_mode(0o600))?;
        assert!(endpoint.attach().is_err());
        assert!(!home.path().join("calls").exists());
        Ok(())
    }

    fn prepare_runtime(endpoint: &Endpoint) -> Result<()> {
        let runtime = endpoint.home.join("data/agent-hub/run");
        fs::create_dir_all(&runtime)?;
        fs::set_permissions(runtime, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    fn listen(endpoint: &Endpoint) -> Result<UnixListener> {
        prepare_runtime(endpoint)?;
        let listener = UnixListener::bind(endpoint.socket())?;
        fs::set_permissions(endpoint.socket(), fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    fn respond(listener: UnixListener, reply: String) -> Result<()> {
        let (mut stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line)?,
            serde_json::from_str::<serde_json::Value>(
                HELLO.lines().next().context("missing request")?
            )?
        );
        writeln!(stream, "{reply}")?;
        Ok(())
    }

    fn reply() -> Result<String> {
        Ok(HELLO.lines().nth(1).context("missing reply")?.to_owned())
    }

    fn installation(home: &Path) -> Result<Installation> {
        let binary = home.join("Hub test");
        fs::write(home.join("hello.jsonl"), HELLO)?;
        fs::write(
            &binary,
            include_bytes!("../../../../ferron/tests/agent-hub-service.py"),
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        discover(Some(&binary), &[])
    }

    #[test]
    fn desktop_requires_current_consent_and_the_same_private_profile() -> Result<()> {
        let (home, endpoint, access, selection) = stand()?;
        let program = installation(home.path())?;
        let token = AtomicBool::new(false);
        assert!(
            endpoint
                .open_desktop(&Access::default(), &selection, &program, &token)
                .is_err()
        );
        assert!(!home.path().join("calls").exists());
        endpoint.open_desktop(&access, &selection, &program, &token)?;
        let calls = fs::read_to_string(home.path().join("calls"))?;
        assert_eq!(
            calls,
            "--help\n--version\n--capabilities-json\n--open-desktop\n"
        );
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o755))?;
        assert!(
            endpoint
                .open_desktop(&access, &selection, &program, &token)
                .is_err()
        );
        assert_eq!(fs::read_to_string(home.path().join("calls"))?, calls);
        Ok(())
    }

    #[test]
    fn running_service_uses_hello_without_starting_or_disclosing_project() -> Result<()> {
        let (home, endpoint, access, selection) = stand()?;
        let program = installation(home.path())?;
        let listener = listen(&endpoint)?;
        let reply = reply()?
            .replace("tasks.read", "tasks.read\",\"future")
            .replace("\"result\":{", "\"result\":{\"extra\":true,");
        let server = thread::spawn(move || respond(listener, reply));
        let connection = endpoint.connect(
            &access,
            &selection,
            Launch::Explicit(&program),
            Arc::default(),
        )?;
        assert_eq!(connection.welcome().version, protocol::VERSION);
        assert!(connection.supports("events.subscribe"));
        assert!(!connection.supports("tasks.create") && !connection.supports("future"));
        assert!(!home.path().join("calls").exists());
        server.join().map_err(|_| anyhow::anyhow!("stand failed"))?
    }

    #[test]
    fn working_owner_requires_complete_capabilities_before_project_disclosure() -> Result<()> {
        let capabilities = [
            "tasks.read",
            "tasks.write",
            "agents.select",
            "context",
            "context.confirm",
            "context.snapshot",
            "git.prepare",
            "git.context",
            "review",
        ];
        for (version, omitted, review, accepted) in [
            ("1.0", "", false, false),
            ("1.5", "", false, false),
            ("1.6", "agents.select", false, false),
            ("1.6", "context.confirm", false, false),
            ("1.6", "context.snapshot", false, false),
            ("1.6", "tasks.write", false, false),
            ("1.6", "agents.select", true, false),
            ("1.6", "review", true, false),
            ("1.9", "", true, true),
            ("1.9", "", false, true),
            ("1.6", "", true, true),
            ("1.6", "", false, true),
        ] {
            let (stream, mut owner) = Stream::pair()?;
            let mut response: serde_json::Value = serde_json::from_str(&reply()?)?;
            response["result"]["version"] = version.into();
            response["result"]["capabilities"] = serde_json::to_value(
                capabilities
                    .iter()
                    .filter(|name| **name != omitted)
                    .collect::<Vec<_>>(),
            )?;
            let server = thread::spawn(move || -> Result<()> {
                owner.set_read_timeout(Some(TIMEOUT))?;
                let mut reader = BufReader::new(owner.try_clone()?);
                let mut request = String::new();
                reader.read_line(&mut request)?;
                let frame: serde_json::Value = serde_json::from_str(&request)?;
                assert_eq!(frame["method"], "system.hello");
                assert_eq!(frame["params"]["max_version"], "1.9");
                response["id"] = frame["id"].clone();
                writeln!(owner, "{response}")?;
                assert_eq!(reader.read_line(&mut request)?, 0);
                Ok(())
            });
            let mode = if review {
                Negotiation::Review(true)
            } else {
                Negotiation::Current(true)
            };
            let result =
                Connection::negotiate(stream, Arc::default(), Instant::now() + TIMEOUT, mode);
            assert_eq!(
                result.is_ok(),
                accepted,
                "{version}, missing {omitted}, review {review}"
            );
            drop(result);
            server
                .join()
                .map_err(|_| anyhow::anyhow!("owner stopped"))??;
        }
        Ok(())
    }

    #[test]
    fn separate_channels_negotiate_session_without_changing_acp_or_legacy_grants() -> Result<()> {
        for (version, mode, action, method) in [
            (
                "1.7",
                Negotiation::Extension("templates"),
                "templates",
                "access.request",
            ),
            ("1.8", Negotiation::Office(None), "teams", "access.request"),
            ("1.9", Negotiation::Office(None), "teams", "access.session"),
            (
                "1.9",
                Negotiation::Extension("templates"),
                "templates",
                "access.session",
            ),
            (
                "1.9",
                Negotiation::Extension("acp"),
                "acp",
                "access.request",
            ),
            (
                "1.9",
                Negotiation::Current(true),
                "git.prepare",
                "access.session",
            ),
            ("1.9", Negotiation::Review(true), "review", "access.session"),
            (
                "1.9",
                Negotiation::Automation,
                "automation.read",
                "access.session",
            ),
        ] {
            let (stream, mut owner) = Stream::pair()?;
            let mut response: serde_json::Value = serde_json::from_str(&reply()?)?;
            response["result"]["version"] = version.into();
            let mut caps = vec![
                "tasks.read",
                "tasks.write",
                "interactions",
                "agents.select",
                "context",
                "context.confirm",
                "context.snapshot",
                "git.prepare",
                "review",
                "templates",
                "acp",
                "teams",
                "automation.read",
            ];
            if version == "1.9" {
                caps.push("access.session");
            }
            response["result"]["capabilities"] = serde_json::to_value(caps)?;
            let server = thread::spawn(move || -> Result<()> {
                owner.set_read_timeout(Some(TIMEOUT))?;
                let mut reader = BufReader::new(owner.try_clone()?);
                let mut request = String::new();
                reader.read_line(&mut request)?;
                let frame: serde_json::Value = serde_json::from_str(&request)?;
                assert_eq!(frame["params"]["min_version"], "1.0");
                assert_eq!(frame["params"]["max_version"], "1.9");
                response["id"] = frame["id"].clone();
                writeln!(owner, "{response}")?;
                request.clear();
                reader.read_line(&mut request)?;
                let frame: serde_json::Value = serde_json::from_str(&request)?;
                assert_eq!(frame["method"], method);
                Ok(())
            });
            let mut connection =
                Connection::negotiate(stream, Arc::default(), Instant::now() + TIMEOUT, mode)?;
            assert!(
                connection
                    .request_extension_access(hub_protocol::AccessRequest {
                        operation_id: hub_protocol::OperationId(uuid::Uuid::new_v4()),
                        root: "/work/project".into(),
                        actions: vec!["tasks.read".into(), "tasks.write".into(), action.into()]
                    })
                    .is_err()
            );
            server
                .join()
                .map_err(|_| anyhow::anyhow!("access stand failed"))??;
        }
        Ok(())
    }

    #[test]
    fn empty_capabilities_still_support_access_methods() -> Result<()> {
        let (_home, endpoint, access, selection) = stand()?;
        let listener = listen(&endpoint)?;
        let response = reply()?.replace("\"tasks.read\"", "");
        let server = thread::spawn(move || respond(listener, response));
        let connection =
            endpoint.connect(&access, &selection, Launch::AttachOnly, Arc::default())?;
        server
            .join()
            .map_err(|_| anyhow::anyhow!("stand failed"))??;
        assert!(connection.welcome().capabilities.is_empty());
        for method in [
            "access.request",
            "access.status",
            "access.bind",
            "access.revoke",
        ] {
            assert!(connection.supports(method), "{method}");
        }
        for method in [
            "access.unknown",
            "events.subscribe",
            "tasks.start",
            "unknown",
        ] {
            assert!(!connection.supports(method), "{method}");
        }
        Ok(())
    }

    #[test]
    fn slow_probes_share_one_deadline() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let (home, endpoint, access, selection) = stand()?;
        let program = installation(home.path())?;
        fs::write(home.path().join("slow"), "")?;
        let started = Instant::now();
        assert!(
            endpoint
                .connect(
                    &access,
                    &selection,
                    Launch::Explicit(&program),
                    Arc::default()
                )
                .is_err()
        );
        let elapsed = started.elapsed();
        assert_eq!(
            fs::read_to_string(home.path().join("calls"))?,
            "--help\n--version\n"
        );
        assert!(
            elapsed >= TIMEOUT && elapsed < TIMEOUT + Duration::from_millis(500),
            "{elapsed:?}"
        );
        Ok(())
    }

    #[test]
    fn incompatible_or_uncorrelated_hello_blocks_connection() -> Result<()> {
        for response in [
            reply()?.replace("\"1.0\"", "\"2.0\""),
            reply()?.replace("\"1\"", "\"2\""),
            reply()?.replace("1048576", "0"),
        ] {
            let (_home, endpoint, access, selection) = stand()?;
            let listener = listen(&endpoint)?;
            let server = thread::spawn(move || respond(listener, response));
            assert!(
                endpoint
                    .connect(&access, &selection, Launch::AttachOnly, Arc::default())
                    .is_err()
            );
            server
                .join()
                .map_err(|_| anyhow::anyhow!("stand failed"))??;
        }
        Ok(())
    }

    #[test]
    fn endpoint_rejects_redirects_permissions_and_stale_socket_without_unlinking() -> Result<()> {
        let (home, endpoint, access, selection) = stand()?;
        let program = installation(home.path())?;
        let path = endpoint.socket();
        prepare_runtime(&endpoint)?;
        fs::write(&path, "keep")?;
        assert!(
            endpoint
                .connect(
                    &access,
                    &selection,
                    Launch::Explicit(&program),
                    Arc::default()
                )
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path)?, "keep");
        fs::remove_file(&path)?;
        symlink(home.path().join("elsewhere"), &path)?;
        assert!(endpoint.attach().is_err());
        fs::remove_file(&path)?;
        // Bind without listening so no concurrent fork can keep a listener alive.
        let socket = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )?;
        net::bind(&socket, &SocketAddrUnix::new(path.as_path())?)?;
        drop(socket);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
        assert!(endpoint.attach().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        assert!(endpoint.attach()?.is_none() && path.exists());
        fs::set_permissions(
            home.path().join("data/agent-hub/run"),
            fs::Permissions::from_mode(0o755),
        )?;
        assert!(endpoint.attach().is_err());
        prepare_runtime(&endpoint)?;
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o755))?;
        assert!(endpoint.attach().is_err());
        assert!(!home.path().join("calls").exists());
        Ok(())
    }

    #[test]
    fn disabled_or_changed_installation_never_starts() -> Result<()> {
        let (home, endpoint, access, selection) = stand()?;
        let program = installation(home.path())?;
        assert!(
            endpoint
                .connect(&access, &selection, Launch::default(), Arc::default())
                .is_err()
        );
        assert!(
            endpoint
                .connect(
                    &Access::default(),
                    &selection,
                    Launch::Explicit(&program),
                    Arc::default()
                )
                .is_err()
        );
        assert!(
            endpoint
                .connect(
                    &access,
                    &selection,
                    Launch::SavedConsent(&program),
                    Arc::new(AtomicBool::new(true))
                )
                .is_err()
        );
        fs::write(program.path(), "changed")?;
        assert!(
            endpoint
                .connect(
                    &access,
                    &selection,
                    Launch::Explicit(&program),
                    Arc::default()
                )
                .is_err()
        );
        assert!(!home.path().join("calls").exists());
        Ok(())
    }

    #[test]
    fn two_windows_start_once_and_dropping_one_does_not_stop_the_service() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let (home, endpoint, access, selection) = stand()?;
        let program = installation(home.path())?;
        let second = Endpoint::isolated("test", home.path())?;
        thread::scope(|scope| -> Result<()> {
            let other = scope.spawn(|| {
                second.connect(
                    &access,
                    &selection,
                    Launch::SavedConsent(&program),
                    Arc::default(),
                )
            });
            drop(endpoint.connect(
                &access,
                &selection,
                Launch::Explicit(&program),
                Arc::default(),
            )?);
            drop(
                other
                    .join()
                    .map_err(|_| anyhow::anyhow!("second window failed"))??,
            );
            Ok(())
        })?;
        let calls = fs::read_to_string(home.path().join("calls"))?;
        assert_eq!(calls.lines().filter(|line| *line == "--service").count(), 1);
        let deadline = Instant::now() + TIMEOUT;
        while !home.path().join("done").exists() {
            ensure!(Instant::now() < deadline, "service did not finish");
            thread::sleep(POLL);
        }
        Ok(())
    }

    #[test]
    fn losing_launcher_reconnects_to_winner() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let (home, endpoint, access, selection) = stand()?;
        let program = installation(home.path())?;
        fs::write(home.path().join("lose"), "")?;
        let winner = endpoint.clone();
        let server = thread::spawn(move || -> Result<()> {
            let deadline = Instant::now() + TIMEOUT;
            while !fs::read_to_string(winner.home.join("calls"))
                .is_ok_and(|calls| calls.contains("--service"))
            {
                ensure!(Instant::now() < deadline, "launcher missing");
                thread::sleep(POLL);
            }
            thread::sleep(POLL);
            respond(listen(&winner)?, reply()?)
        });
        let connection = endpoint.connect(
            &access,
            &selection,
            Launch::Explicit(&program),
            Arc::default(),
        )?;
        assert!(connection.supports("projects.resolve"));
        server
            .join()
            .map_err(|_| anyhow::anyhow!("winner failed"))?
    }

    #[test]
    #[ignore = "requires the isolated H02.2 Hub test binary in FERRON_TEST_HUB"]
    fn isolated_owner_reuses_pid_without_claiming_ipc() -> Result<()> {
        let _fixture = crate::test_support::executable_fixture()?;
        let (home, endpoint, access, selection) = stand()?;
        let program = discover(
            Some(Path::new(
                &std::env::var_os("FERRON_TEST_HUB").context("missing test Hub")?,
            )),
            &[],
        )?;
        let token = AtomicBool::default();
        assert!(
            endpoint
                .start_isolated_owner(&access, &selection, Launch::AttachOnly, &token)
                .is_err()
        );
        assert!(!home.path().join("data").exists());
        let first = endpoint.start_isolated_owner(
            &access,
            &selection,
            Launch::Explicit(&program),
            &token,
        )?;
        let next = endpoint.start_isolated_owner(
            &access,
            &selection,
            Launch::SavedConsent(&program),
            &token,
        );
        let supports_ipc = program
            .probe_in(&token, Some(home.path()), Instant::now() + TIMEOUT)?
            .service;
        let connected = endpoint.connect(
            &access,
            &selection,
            Launch::Explicit(&program),
            Arc::default(),
        );
        let negotiated = connected
            .as_ref()
            .is_ok_and(|connection| connection.supports("events.subscribe"));
        drop(connected);
        let (status, _) = program.run(
            "--stop-idle-service",
            Instant::now() + Duration::from_secs(7),
            &token,
            Some(home.path()),
        )?;
        ensure!(status.success(), "Could not clean up isolated owner");
        assert_eq!(first, next?);
        assert_eq!(negotiated, supports_ipc);
        Ok(())
    }

    #[test]
    fn buffered_event_is_visible_without_another_socket_write() -> Result<()> {
        let (stream, mut peer) = Stream::pair()?;
        let data = format!("{}\n{}\n", reply()?, "{}");
        peer.write_all(data.as_bytes())?;
        let connection = Connection::hello(stream, Arc::default(), Instant::now() + TIMEOUT)?;
        assert!(connection.readable()?);
        Ok(())
    }

    #[test]
    fn cancelled_hello_cannot_install_a_late_welcome() -> Result<()> {
        let (stream, mut peer) = Stream::pair()?;
        // Cancellation may drop every client descriptor before the server writes.
        let keep_alive = stream.try_clone()?;
        let cancelled = Arc::new(AtomicBool::default());
        let signal = cancelled.clone();
        let server = thread::spawn(move || -> Result<()> {
            let request: serde_json::Value = hub_protocol::read(&mut BufReader::new(&peer))?;
            ensure!(request["method"] == "system.hello");
            let welcome = reply()?;
            signal.store(true, Ordering::Release);
            writeln!(peer, "{welcome}")?;
            Ok(())
        });
        let result = Connection::hello(stream, cancelled, Instant::now() + TIMEOUT);
        server
            .join()
            .map_err(|_| anyhow::anyhow!("stand failed"))??;
        drop(keep_alive);
        let error = result.err().context("Accepted a cancelled hello")?;
        let cause = error
            .downcast_ref::<io::Error>()
            .context("Expected I/O cancellation")?;
        assert_eq!(cause.kind(), io::ErrorKind::Other);
        assert_eq!(cause.to_string(), "Cancelled");
        Ok(())
    }

    #[test]
    fn stalled_hello_is_bounded() -> Result<()> {
        let (stream, _peer) = Stream::pair()?;
        assert!(Connection::hello(stream, Arc::default(), Instant::now() + POLL).is_err());
        Ok(())
    }
}
