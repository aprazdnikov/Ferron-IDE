#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
pub mod client;
pub mod discovery;
pub mod memory;
pub mod policy;
pub mod protocol;
pub mod review;
use policy::{Access, Channel};
#[cfg(test)]
mod test_support;
use std::{
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub profile: String,
    pub machine: String,
    pub canonical_root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub selection: Selection,
    pub project: String,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Disabled,
    NotInstalled,
    Connecting,
    Incompatible,
    Ready,
    Stale,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Denied,
    NotInstalled,
    Incompatible,
    Disconnected,
    IncompleteFrame,
    InvalidFrame,
    TooLarge,
    Protocol(protocol::ErrorKind),
    NotReady,
}

pub trait HubConnection {
    type Request;
    type Reply;
    /// Dropping the handle must unsubscribe only this window.
    type Subscription;
    fn probe(&self, selection: &Selection) -> Result<(), Failure>;
    fn hello(&self, selection: &Selection, generation: u64) -> Result<(), Failure>;
    fn authorize(&self, selection: &Selection, generation: u64) -> Result<(), Failure>;
    fn resolve(&self, selection: &Selection, generation: u64) -> Result<String, Failure>;
    fn subscribe(&self, binding: &Binding) -> Result<Self::Subscription, Failure>;
    fn request(&self, binding: &Binding, request: Self::Request) -> Result<(), Failure>;
    /// Release the channel without stopping work owned by Hub.
    fn disconnect(&self, generation: u64);
}

pub struct WindowSession<C: HubConnection> {
    connection: Rc<C>,
    selection: Selection,
    state: State,
    channel: Option<u64>,
    active: Option<(Binding, C::Subscription)>,
    content: Option<C::Reply>,
    pub draft: String,
    #[cfg(feature = "ferron")]
    observers: Vec<gpui::Subscription>,
}

impl<C: HubConnection> WindowSession<C> {
    #[cfg(any(test, feature = "ferron"))]
    fn new(connection: &Rc<C>, selection: Selection) -> Self {
        Self {
            connection: connection.clone(),
            selection,
            state: State::Disabled,
            channel: None,
            active: None,
            content: None,
            draft: String::new(),
            #[cfg(feature = "ferron")]
            observers: Vec::new(),
        }
    }

    #[cfg(feature = "ferron")]
    pub fn for_project(
        connection: &Rc<C>,
        selection: Selection,
        project: &gpui::Entity<project::Project>,
        path: project::ProjectPath,
        cx: &mut gpui::App,
    ) -> Result<gpui::Entity<Self>, Failure>
    where
        C: 'static,
    {
        use gpui::AppContext as _;
        use project::trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent};
        let trusted = TrustedWorktrees::try_get_global(cx).ok_or(Failure::Denied)?;
        let store = project.read(cx).worktree_store().downgrade();
        Ok(cx.new(|cx| {
            let mut session = Self::new(connection, selection);
            session.observers.push(cx.subscribe(&trusted, move |this: &mut Self, _, event, cx| {
                // Both changes can arrive before GPUI delivers the first event.
                if matches!(event, TrustedWorktreesEvent::Restricted(source, _) if source == &store) {
                    this.disconnect();
                    cx.notify();
                }
            }));
            session.observers.push(cx.observe_release(project, |this, _, cx| {
                this.disconnect();
                cx.notify();
            }));
            let project = project.downgrade();
            session.observers.push(cx.observe_global::<settings::SettingsStore>(move |this, cx| {
                if let Some(project) = project.upgrade()
                    && !Access::project_permitted(project.read(cx), &path, cx) {
                    this.disconnect();
                    cx.notify();
                }
            }));
            session
        }))
    }

    pub fn state(&self) -> State {
        self.state
    }
    pub fn content(&mut self, access: impl FnOnce() -> Access) -> Option<&C::Reply> {
        self.refresh(access).ok()?;
        self.content.as_ref()
    }

    pub fn disconnect(&mut self) {
        self.active = None;
        self.content = None;
        if let Some(generation) = self.channel.take() {
            self.connection.disconnect(generation);
        }
        self.state = State::Disabled;
    }

    fn fail(&mut self, failure: Failure) -> Failure {
        self.disconnect();
        self.state = match failure {
            Failure::Denied => State::Disabled,
            Failure::NotInstalled => State::NotInstalled,
            Failure::Incompatible => State::Incompatible,
            Failure::Disconnected => State::Stale,
            Failure::Protocol(kind) if kind.reset() == protocol::Reset::Access => State::Disabled,
            Failure::Protocol(kind) if kind.reset() == protocol::Reset::Snapshot => State::Stale,
            Failure::Protocol(protocol::ErrorKind::IncompatibleVersion) => State::Incompatible,
            Failure::IncompleteFrame
            | Failure::InvalidFrame
            | Failure::TooLarge
            | Failure::Protocol(_)
            | Failure::NotReady => State::Failed,
        };
        failure
    }

    pub fn refresh(&mut self, access: impl FnOnce() -> Access) -> Result<(), Failure> {
        if !access().permits(&self.selection, Channel::Hub) {
            return Err(self.fail(Failure::Denied));
        }
        Ok(())
    }

    pub fn probe(&mut self, access: impl FnOnce() -> Access) -> Result<(), Failure> {
        self.refresh(access)?;
        if self.state == State::Disabled {
            return Err(Failure::NotReady);
        }
        self.connection
            .probe(&self.selection)
            .map_err(|error| self.fail(error))
    }

    pub fn reconnect(&mut self, mut access: impl FnMut() -> Access) -> Result<(), Failure> {
        self.refresh(&mut access)?;
        if self.state == State::Disabled {
            return Err(Failure::NotReady);
        }
        self.connect(access)
    }

    pub fn connect(&mut self, mut allowed: impl FnMut() -> Access) -> Result<(), Failure> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.disconnect();
        if !allowed().permits(&self.selection, Channel::Hub) {
            return Err(Failure::Denied);
        }
        self.state = State::Connecting;
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        self.channel = Some(generation);
        self.connection
            .hello(&self.selection, generation)
            .map_err(|error| self.fail(error))?;
        self.refresh(&mut allowed)?;
        self.connection
            .authorize(&self.selection, generation)
            .map_err(|error| self.fail(error))?;
        self.refresh(&mut allowed)?;
        let project = self
            .connection
            .resolve(&self.selection, generation)
            .map_err(|error| self.fail(error))?;
        let binding = Binding {
            selection: self.selection.clone(),
            project,
            generation,
        };
        self.refresh(&mut allowed)?;
        let subscription = self
            .connection
            .subscribe(&binding)
            .map_err(|error| self.fail(error))?;
        self.refresh(&mut allowed)?;
        self.active = Some((binding, subscription));
        self.state = State::Ready;
        Ok(())
    }

    pub fn request(
        &mut self,
        allowed: impl FnOnce() -> Access,
        request: C::Request,
    ) -> Result<Binding, Failure> {
        self.refresh(allowed)?;
        let (binding, _) = self.active.as_ref().ok_or(Failure::NotReady)?;
        let binding = binding.clone();
        self.connection
            .request(&binding, request)
            .map_err(|error| match error {
                Failure::Protocol(kind)
                    if kind.reset() == protocol::Reset::None
                        && kind != protocol::ErrorKind::IncompatibleVersion =>
                {
                    error
                }
                _ => self.fail(error),
            })?;
        Ok(binding)
    }

    pub fn receive(
        &mut self,
        allowed: impl FnOnce() -> Access,
        ticket: &Binding,
        reply: C::Reply,
    ) -> bool {
        if self
            .active
            .as_ref()
            .is_none_or(|(binding, _)| binding != ticket)
        {
            return false;
        }
        if self.refresh(allowed).is_err() {
            return false;
        }
        self.content = Some(reply);
        true
    }
}

impl<C: HubConnection> Drop for WindowSession<C> {
    fn drop(&mut self) {
        self.disconnect();
    }
}
