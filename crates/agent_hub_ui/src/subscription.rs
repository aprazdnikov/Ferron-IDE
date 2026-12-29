mod alerts;
use super::memory::config;
use agent_hub::{
    Selection,
    client::{
        agent_hub::{AccessScope, Phase, Session, select},
        connection::Endpoint,
    },
    discovery::discover,
    policy::{Access, Channel, Consent},
};
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PathPromptOptions, Task};
use project::{
    Project, ProjectPath,
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
};
use settings::{AgentHubSettingsContent, SettingsStore, UiLanguage};
use std::path::{Path, PathBuf};
use ui::prelude::*;
use util::{ResultExt as _, rel_path::RelPath};
use workspace::ModalView;

fn offer_start(phase: Phase, linux: bool) -> bool {
    if linux {
        phase != Phase::Incompatible
    } else {
        phase == Phase::Disconnected
    }
}

#[cfg(test)]
#[test]
fn native_start_is_not_a_recovery_for_failed_trust_or_desktop_consent() {
    assert!(offer_start(Phase::Disconnected, false));
    for phase in [
        Phase::Failed,
        Phase::Denied,
        Phase::DesktopRequired,
        Phase::ProfileChanged,
        Phase::Incompatible,
        Phase::TimedOut,
        Phase::Stale,
    ] {
        assert!(!offer_start(phase, false));
    }
}

fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::TimedOut => "Agent Hub did not respond in time.",
        Phase::ProfileChanged => "Profile directory changed. Reconnect to request fresh access.",
        Phase::Disconnected => "Disconnected",
        Phase::Connecting => "Connecting to Agent Hub…",
        Phase::DesktopRequired if !cfg!(target_os = "linux") => {
            "Open Agent Hub Desktop manually in your system account. Then select Connect to running Hub and approve the request in Desktop."
        }
        Phase::DesktopRequired => "Open Agent Hub Desktop with this profile, then reconnect.",
        Phase::Pending => "Waiting for approval in Agent Hub Desktop…",
        Phase::Denied => "Project access denied",
        Phase::Expired => "Access request expired",
        Phase::ProjectMismatch => "Project mismatch. Request access again",
        Phase::Revoked => "Project access revoked",
        Phase::Incompatible => "Incompatible Agent Hub service",
        Phase::Ready => "Project connected",
        Phase::Stale => "Connection lost. Restoring the project snapshot…",
        Phase::Failed => "Check the profile directory, permissions and Hub service.",
        Phase::Forgetting => "Revoking access…",
        Phase::RevokeFailed => "Binding removed locally. Verify revocation in Agent Hub.",
    }
}

mod automation;
mod diagnostics;
pub(crate) mod hub_panel;
mod task_board;
mod teams;
pub use diagnostics::settings_panel;

#[derive(Default)]
struct Sessions(std::collections::HashMap<gpui::EntityId, Entity<Subscription>>);
impl gpui::Global for Sessions {}

pub(super) fn panel(
    owner: Entity<workspace::Workspace>,
    workspace: &workspace::Workspace,
    cx: &mut App,
) -> Entity<Subscription> {
    let id = owner.entity_id();
    if let Some(panel) = cx.default_global::<Sessions>().0.get(&id) {
        return panel.clone();
    }
    let project = workspace.project().clone();
    let source = workspace
        .active_item(cx)
        .and_then(|item| item.project_path(cx));
    let panel = cx.new(|cx| Subscription::new(project, source, owner, cx));
    cx.default_global::<Sessions>().0.insert(id, panel.clone());
    panel
}

pub(super) fn release(id: gpui::EntityId, cx: &mut App) {
    alerts::remove(id, cx);
    if let Some(panel) = cx.default_global::<Sessions>().0.remove(&id) {
        panel.update(cx, |panel, cx| {
            panel.clear_access();
            cx.notify();
        });
    }
}

type Bookmarks = std::rc::Rc<
    std::cell::RefCell<std::collections::HashMap<String, agent_hub::client::acp::Bookmark>>,
>;
pub(super) struct Subscription {
    bookmarks: Bookmarks,
    focus: FocusHandle,
    connect_focus: FocusHandle,
    restore_focus: FocusHandle,
    disconnect_focus: FocusHandle,
    forget_focus: FocusHandle,
    owner: gpui::WeakEntity<workspace::Workspace>,
    project: Entity<Project>,
    source: Option<ProjectPath>,
    path: Option<ProjectPath>,
    explicit_root: bool,
    profile: Option<PathBuf>,
    settings: AgentHubSettingsContent,
    session: Option<Session>,
    collaboration_receipts: agent_hub::client::collaboration::Receipts,
    remote_starts: task_board::RemoteStarts,
    // Session replacement also replaces the pinned profile and directory handles.
    pending_creation: Option<task_board::PendingCreation>,
    context_drafts:
        std::collections::HashMap<crate::context::DraftKey, crate::context::ContextDraft>,
    direct_ssh: Option<Selection>,
    failed: bool,
    profile_error: bool,
    profile_picker: Option<Task<()>>,
    apply_profile_settings: bool,
    revoke_unconfirmed: bool,
    trust_revision: u64,
    _subscriptions: Vec<gpui::Subscription>,
    refresh_task: Option<Task<()>>,
}

pub(super) struct Dialog {
    panel: Entity<Subscription>,
    _dismiss: gpui::Subscription,
}
impl Dialog {
    pub fn new(panel: Entity<Subscription>, cx: &mut Context<Self>) -> Self {
        let dismiss = cx.subscribe(&panel, |_, _, _: &DismissEvent, cx| cx.emit(DismissEvent));
        Self {
            panel,
            _dismiss: dismiss,
        }
    }
}
impl ModalView for Dialog {}
impl EventEmitter<DismissEvent> for Dialog {}
impl Focusable for Dialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.panel.focus_handle(cx)
    }
}
impl Render for Dialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.panel.clone()
    }
}
impl EventEmitter<DismissEvent> for Subscription {}
impl Focusable for Subscription {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn configured_profile(settings: &AgentHubSettingsContent) -> Option<PathBuf> {
    if settings.profile.is_none() {
        return Endpoint::working_profile();
    }
    if !cfg!(target_os = "linux") {
        return None;
    }
    settings
        .profile
        .as_ref()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn update_profile(
    profile: &mut Option<PathBuf>,
    phase: Option<Phase>,
    choice: anyhow::Result<Option<Vec<PathBuf>>>,
) -> anyhow::Result<bool> {
    if phase == Some(Phase::Forgetting) {
        return Ok(false);
    }
    let Some(paths) = choice? else {
        return Ok(false);
    };
    let [path] = paths.as_slice() else {
        anyhow::bail!("Expected one profile directory")
    };
    if profile.as_ref() == Some(path) {
        return Ok(false);
    }
    *profile = Some(path.clone());
    Ok(true)
}

impl Subscription {
    pub fn new(
        project: Entity<Project>,
        source: Option<ProjectPath>,
        owner: Entity<workspace::Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = config(cx);
        let profile = configured_profile(&settings);
        let roots = project
            .read(cx)
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).id())
            .collect::<Vec<_>>();
        let path = match roots.as_slice() {
            [worktree_id] => Some(ProjectPath {
                worktree_id: *worktree_id,
                path: RelPath::empty_arc(),
            }),
            _ => None,
        };
        let mut subscriptions = vec![
            cx.observe_global::<SettingsStore>(|this, cx| {
                let next = config(cx);
                if this.settings != next {
                    this.settings = next;
                    this.apply_profile_settings = true;
                    this.profile_picker = None;
                    if this.settings.enabled != Some(true) {
                        this.clear_access();
                        // Boards may save a bookmark when dropped after this observer runs.
                        this.bookmarks = Default::default();
                        this.remote_starts = Default::default();
                        this.collaboration_receipts = Default::default();
                        cx.emit(DismissEvent);
                    } else if !this.forgetting() {
                        this.clear_access();
                    }
                }
                this.refresh(cx);
            }),
            cx.subscribe(&owner, |this, owner, event, cx| {
                if matches!(event, workspace::Event::ActiveItemChanged) {
                    this.source = owner
                        .read(cx)
                        .active_item(cx)
                        .and_then(|item| item.project_path(cx));
                    this.refresh(cx);
                }
            }),
            cx.observe(&project, |this, _, cx| this.refresh(cx)),
        ];
        if let Some(trust) = TrustedWorktrees::try_get_global(cx) {
            let store = project.read(cx).worktree_store().downgrade();
            subscriptions.push(cx.subscribe(&trust, move |this, _, event, cx| {
                if matches!(event,TrustedWorktreesEvent::Restricted(target,_) if target==&store) {
                    this.trust_revision += 1;
                    this.clear_access();
                }
                cx.notify();
            }));
        }
        Self {
            focus: cx.focus_handle(),
            connect_focus: cx.focus_handle(),
            restore_focus: cx.focus_handle(),
            disconnect_focus: cx.focus_handle(),
            forget_focus: cx.focus_handle(),
            owner: owner.downgrade(),
            project,
            source,
            path,
            explicit_root: false,
            profile,
            settings,
            session: None,
            collaboration_receipts: Default::default(),
            remote_starts: Default::default(),
            bookmarks: Default::default(),
            pending_creation: None,
            context_drafts: Default::default(),
            direct_ssh: None,
            failed: false,
            profile_error: false,
            profile_picker: None,
            apply_profile_settings: false,
            revoke_unconfirmed: false,
            trust_revision: 0,
            _subscriptions: subscriptions,
            refresh_task: None,
        }
    }

    fn roots(&self, cx: &App) -> Vec<PathBuf> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).abs_path().to_path_buf())
            .collect()
    }

    #[cfg(any(
        all(target_os = "linux", target_arch = "x86_64"),
        target_os = "macos",
        all(windows, target_arch = "x86_64")
    ))]
    fn ssh(&self, cx: &App) -> Option<agent_hub::client::agent_hub::HubSsh> {
        let project = self.project.read(cx);
        if !matches!(
            project.remote_connection_state(cx),
            Some(agent_hub::client::agent_hub::ConnectionState::Connected)
        ) {
            return None;
        }
        project
            .remote_client()?
            .read(cx)
            .remote_connection()?
            .hub_ssh()
    }

    pub(super) fn working_selection(&self, cx: &App) -> Option<Selection> {
        let (selection, _) = self.permission(cx)?;
        if selection.machine != "local" {
            let session = self.session.as_ref()?;
            return (session.selection() == &selection && session.remote_endpoint().is_some())
                .then_some(selection);
        }
        (selection.machine == "local"
            && Path::new(&selection.profile) == Endpoint::working_profile()?)
        .then_some(selection)
    }

    pub(super) fn endpoint(&self, selection: &Selection, cx: &App) -> anyhow::Result<Endpoint> {
        if selection.machine != "local" {
            anyhow::ensure!(
                self.working_selection(cx).as_ref() == Some(selection),
                "SSH project changed"
            );
            return self
                .session
                .as_ref()
                .and_then(Session::remote_endpoint)
                .ok_or_else(|| anyhow::anyhow!("SSH unavailable"));
        }
        anyhow::ensure!(
            selection.machine == "local" && self.project.read(cx).is_local(),
            "SSH requires a remote bridge"
        );
        if self.working_selection(cx).as_ref() == Some(selection)
            && let Some(session) = self
                .session
                .as_ref()
                .filter(|session| session.selection() == selection)
        {
            return session.local_endpoint();
        }
        self.initial_endpoint(selection, cx)
    }

    fn initial_endpoint(&self, selection: &Selection, cx: &App) -> anyhow::Result<Endpoint> {
        anyhow::ensure!(
            selection.machine == "local" && self.project.read(cx).is_local(),
            "Local project required"
        );
        if self.working_selection(cx).as_ref() == Some(selection) {
            Endpoint::working(discover(
                self.settings.binary.as_deref().map(Path::new),
                &self.roots(cx),
            )?)
        } else {
            anyhow::ensure!(
                Endpoint::working_profile().as_deref() != Some(Path::new(&selection.profile)),
                "Access changed"
            );
            Endpoint::isolated(&selection.profile, Path::new(&selection.profile))
        }
    }

    fn permission(&self, cx: &App) -> Option<(Selection, Access)> {
        if self.settings.enabled != Some(true) || self.settings != config(cx) {
            return None;
        }
        let path = self.path.as_ref()?;
        let project = self.project.read(cx);
        let root = project
            .worktree_for_id(path.worktree_id, cx)?
            .read(cx)
            .abs_path();
        let selection = if project.is_local() {
            let profile = self.profile.as_ref()?;
            if !agent_hub::discovery::outside_projects(profile, &self.roots(cx)) {
                return None;
            }
            Selection {
                profile: profile.to_str()?.into(),
                machine: "local".into(),
                canonical_root: root.to_path_buf(),
            }
        } else {
            #[cfg(any(
                all(target_os = "linux", target_arch = "x86_64"),
                target_os = "macos",
                all(windows, target_arch = "x86_64")
            ))]
            {
                agent_hub::client::agent_hub::ssh_selection(&self.ssh(cx)?, root.to_path_buf())
            }
            #[cfg(not(any(
                all(target_os = "linux", target_arch = "x86_64"),
                target_os = "macos",
                all(windows, target_arch = "x86_64")
            )))]
            {
                return None;
            }
        };
        let file = self
            .source
            .as_ref()
            .filter(|source| source.worktree_id == path.worktree_id)
            .unwrap_or(path);
        let access = Access::for_project(
            project,
            file,
            Some(Consent {
                selection: selection.clone(),
                channel: Channel::Hub,
            }),
            cx,
        );
        access
            .session_permitted(&selection)
            .then_some((selection, access))
    }

    #[cfg(any(all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
    pub(crate) fn visit_remote(
        source: &Entity<Self>,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<Task<anyhow::Result<()>>> {
        let live = source.clone();
        let source = source.read(cx);
        let expected = source.current(cx).map_err(anyhow::Error::msg)?.session_id;
        let selection = source
            .working_selection(cx)
            .ok_or_else(|| anyhow::anyhow!("SSH unavailable"))?;
        anyhow::ensure!(
            selection.machine != "local" && !paths.is_empty(),
            "SSH required"
        );
        for path in &paths {
            let value = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid SSH path"))?;
            anyhow::ensure!(
                path.is_absolute()
                    && !value.chars().any(char::is_control)
                    && !value
                        .split('/')
                        .skip(1)
                        .any(|part| matches!(part, "" | "." | "..")),
                "Invalid SSH path"
            );
        }
        let project = source.project.clone();
        let options = project
            .read(cx)
            .remote_connection_options(cx)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("SSH unavailable"))?;
        let owner = source
            .owner
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("Window closed"))?;
        let app = owner.read(cx).app_state().clone();
        let owner = owner.downgrade();
        Ok(window.spawn(cx, async move |cx| {
            git_ui_core::worktree_picker::open_verified_remote_worktree(
                options,
                paths,
                app,
                owner,
                move |session, cx| {
                    anyhow::ensure!(
                        live.read(cx)
                            .current(cx)
                            .is_ok_and(|snapshot| snapshot.session_id == expected)
                            && live.read(cx).working_selection(cx).as_ref() == Some(&selection),
                        "SSH access changed"
                    );
                    for client in [project.read(cx).remote_client(), Some(session.clone())] {
                        let ssh = client
                            .and_then(|client| client.read(cx).remote_connection()?.hub_ssh())
                            .ok_or_else(|| anyhow::anyhow!("SSH unavailable"))?;
                        anyhow::ensure!(
                            agent_hub::client::agent_hub::ssh_selection(
                                &ssh,
                                selection.canonical_root.clone()
                            ) == selection,
                            "SSH identity changed"
                        );
                    }
                    Ok(())
                },
                cx,
            )
            .await
        }))
    }

    fn forgetting(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.state().phase == Phase::Forgetting)
    }

    fn change_selection(&mut self) {
        self.direct_ssh = None;
        self.pending_creation = None;
        self.context_drafts.clear();
        if let Some(session) = self.session.take() {
            self.revoke_unconfirmed |= session.state().phase == Phase::RevokeFailed;
        }
        self.failed = false;
    }

    fn invalidate_access(&mut self, _cx: &App) {
        #[cfg(any(
            all(target_os = "linux", target_arch = "x86_64"),
            target_os = "macos",
            all(windows, target_arch = "x86_64")
        ))]
        if self.project.read(_cx).is_via_remote_server()
            && !matches!(
                self.project.read(_cx).remote_connection_state(_cx),
                Some(agent_hub::client::agent_hub::ConnectionState::Connected)
            )
            && let Some(session) = self.session.as_mut()
            && session.selection().machine.starts_with("ssh://")
            && session.has_binding()
        {
            if session.state().phase != Phase::Disconnected {
                session.disconnect();
            }
            self.pending_creation = None;
            self.context_drafts.clear();
            return;
        }
        self.clear_access();
    }

    fn clear_access(&mut self) {
        self.direct_ssh = None;
        self.pending_creation = None;
        self.context_drafts.clear();
        if let Some(session) = self.session.take() {
            self.revoke_unconfirmed |= session.has_binding()
                || matches!(
                    session.state().phase,
                    Phase::Forgetting | Phase::RevokeFailed
                );
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        if !self.explicit_root && project.visible_worktrees(cx).count() != 1
            || self.path.as_ref().is_some_and(|path| {
                !project
                    .visible_worktrees(cx)
                    .any(|tree| tree.read(cx).id() == path.worktree_id)
            })
        {
            self.path = None;
            self.explicit_root = false;
        }
        if self.path.is_none() && project.visible_worktrees(cx).count() == 1 {
            self.path = project
                .visible_worktrees(cx)
                .next()
                .map(|tree| ProjectPath {
                    worktree_id: tree.read(cx).id(),
                    path: RelPath::empty_arc(),
                });
        }
        if let Some(session) = &self.session
            && self
                .permission(cx)
                .is_none_or(|(selection, _)| session.selection() != &selection)
        {
            self.invalidate_access(cx);
        }
        if self.session.as_ref().is_none_or(|session| {
            matches!(
                session.state().phase,
                Phase::Denied
                    | Phase::Expired
                    | Phase::Revoked
                    | Phase::Forgetting
                    | Phase::ProfileChanged
                    | Phase::RevokeFailed
            )
        }) {
            self.context_drafts.clear();
        }
        if self.apply_profile_settings && !self.forgetting() {
            self.apply_profile_settings = false;
            self.profile = configured_profile(&self.settings);
            self.change_selection();
        }
        cx.notify();
    }

    fn connect(
        &mut self,
        start: bool,
        approved: Option<&agent_hub::discovery::Installation>,
        scope: AccessScope,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let Some((selection, access)) = self.permission(cx) else {
            anyhow::bail!("Access denied")
        };
        let roots = self.roots(cx);
        let selection = if selection.machine == "local" {
            select(&selection.profile, &roots, Some(&selection.canonical_root))?
        } else {
            anyhow::ensure!(
                !start
                    && roots.contains(&selection.canonical_root)
                    && (!cfg!(windows) || self.direct_ssh.as_ref() == Some(&selection)),
                "SSH access changed"
            );
            selection
        };
        let installation = if start {
            Some(discover(
                self.settings.binary.as_deref().map(Path::new),
                &roots,
            )?)
        } else {
            None
        };
        if start && !cfg!(target_os = "linux") {
            anyhow::ensure!(
                installation.as_ref() == approved && approved.is_some(),
                "Program changed"
            );
        }
        if self
            .session
            .as_ref()
            .is_none_or(|session| !session.can_reconnect(&selection))
        {
            self.pending_creation = None;
            self.context_drafts.clear();
            self.session = Some(if selection.machine == "local" {
                if !cfg!(target_os = "linux") {
                    anyhow::ensure!(access.session_permitted(&selection), "Permission required");
                    discover(self.settings.binary.as_deref().map(Path::new), &roots)?;
                    Endpoint::prepare_profile()?;
                }
                Session::new(self.initial_endpoint(&selection, cx)?, selection)?
            } else {
                #[cfg(any(
                    all(target_os = "linux", target_arch = "x86_64"),
                    target_os = "macos",
                    all(windows, target_arch = "x86_64")
                ))]
                {
                    Session::ssh(
                        self.ssh(cx)
                            .ok_or_else(|| anyhow::anyhow!("SSH disconnected"))?,
                        selection,
                    )?
                }
                #[cfg(not(any(
                    all(target_os = "linux", target_arch = "x86_64"),
                    target_os = "macos",
                    all(windows, target_arch = "x86_64")
                )))]
                {
                    anyhow::bail!("SSH unavailable")
                }
            });
        }
        #[cfg(any(
            all(target_os = "linux", target_arch = "x86_64"),
            target_os = "macos",
            all(windows, target_arch = "x86_64")
        ))]
        if let Some(ssh) = self.ssh(cx)
            && let Some(session) = self.session.as_mut()
        {
            session.replace_ssh(ssh)?;
        }
        if let Some(session) = &mut self.session {
            match scope {
                AccessScope::Read => session.connect_with(access, installation)?,
                AccessScope::Write => session.request_write(access)?,
                AccessScope::WriteWithMessages => session.request_messages(access)?,
                AccessScope::WriteWithDecisions => session.request_interactions(access)?,
            }
            self.revoke_unconfirmed = false;
            let changes = session.changes();
            self.refresh_task = Some(cx.spawn(async move |this, cx| {
                while changes.recv().await.is_ok() {
                    if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                        break;
                    }
                }
            }));
        }
        Ok(())
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        if self.forgetting() {
            return;
        }
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        self.profile_picker = Some(cx.spawn(async move |this, cx| {
            let choice = response
                .await
                .map_err(anyhow::Error::from)
                .and_then(|choice| choice);
            this.update(cx, |this, cx| {
                this.profile_error = false;
                let phase = this.session.as_ref().map(|session| session.state().phase);
                match update_profile(&mut this.profile, phase, choice) {
                    Ok(true) => {
                        this.change_selection();
                    }
                    Ok(false) => {}
                    Err(_) => this.profile_error = true,
                }
                cx.notify();
            })
            .log_err();
        }));
    }
}

impl Render for Subscription {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let allowed = self.permission(cx).is_some();
        if !allowed {
            self.invalidate_access(cx);
        }
        let state = self.session.as_ref().map(Session::state);
        let phase = if self.failed {
            Phase::Failed
        } else {
            state
                .as_ref()
                .map_or(Phase::Disconnected, |state| state.phase)
        };
        let remote = !self.project.read(cx).is_local();
        let message = if remote && phase == Phase::ProfileChanged {
            "The remote Hub profile changed. Request fresh access. To revoke the previous grant, run agent-hub --remote-access and then agent-hub --remote-access revoke REQUEST_ID in the previous profile."
        } else if remote && phase == Phase::Pending {
            "Waiting for approval in the trusted SSH terminal…"
        } else {
            phase_label(phase)
        };
        let instructions = label(if remote && cfg!(windows) {
            "Windows requires pinned OpenSSH and a private known_hosts file. Verify the host key and remote profile before allowing separate connections."
        } else if !remote && !cfg!(target_os = "linux") {
            "Select a local project and approve access in Agent Hub Desktop. Only the current system profile is supported."
        } else if remote {
            "SSH only. Start Agent Hub in a trusted remote terminal with agent-hub --start-service. CLI tools run on that host."
        } else {
            "Select a project root. Use the current Hub profile or choose an isolated profile. Request read access to tasks."
        });
        let mut body = v_flex()
            .track_focus(&self.focus)
            .key_context("AgentHubMemory")
            .elevation_2(cx)
            .p_4()
            .gap_3()
            .w(px(620.).min(window.viewport_size().width - px(32.)))
            .max_h(window.viewport_size().height - px(60.))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(Label::new(label("Agent Hub: Connect Project")).size(LabelSize::Large))
            .child(Label::new(instructions).color(Color::Muted));
        for (index, tree) in self.project.read(cx).visible_worktrees(cx).enumerate() {
            let tree = tree.read(cx);
            let worktree_id = tree.id();
            body = body.child(
                h_flex().child(
                    Button::new(("hub-root", index), tree.abs_path().display().to_string())
                        .disabled(phase == Phase::Forgetting)
                        .toggle_state(
                            self.path
                                .as_ref()
                                .is_some_and(|path| path.worktree_id == worktree_id),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.forgetting() {
                                return;
                            }
                            this.explicit_root = true;
                            if this
                                .path
                                .as_ref()
                                .is_some_and(|path| path.worktree_id == worktree_id)
                            {
                                return;
                            }
                            this.change_selection();
                            this.path = Some(ProjectPath {
                                worktree_id,
                                path: RelPath::empty_arc(),
                            });
                            cx.notify();
                        })),
                ),
            );
        }
        if !cfg!(target_os = "linux") && (!remote || !cfg!(any(target_os = "macos", windows))) {
            if remote {
                body = body.child(
                    Label::new(label(
                        "Agent Hub requires a local project on this platform.",
                    ))
                    .color(Color::Warning),
                );
            } else if let Some(profile) = &self.profile {
                body = body.child(Label::new(profile.display().to_string()));
            } else {
                body = body.child(
                    Label::new(label(
                        "Clear the custom profile in settings to use the current system profile.",
                    ))
                    .color(Color::Warning),
                );
            }
        } else if remote {
            body = body.child(Label::new(label(
                "ACP, MCP and Desktop are unavailable over SSH. There is no local fallback.",
            )));
            if cfg!(any(target_os = "macos", windows)) {
                body = body.child(Label::new(label(
                    "Request message access separately over SSH.",
                )));
            }
            if let Some((selection, _)) = self.permission(cx) {
                body = body
                    .child(Label::new(selection.machine))
                    .child(Label::new(selection.profile));
                if let Some(state) = &state {
                    if let Some(profile) = state.welcome.as_ref().and_then(|welcome| {
                        welcome
                            .capabilities
                            .iter()
                            .find(|value| value.starts_with("remote.profile."))
                    }) {
                        body = body.child(Label::new(profile.clone()));
                    }
                    if let Some(request) = &state.request {
                        body=body.child(Label::new(state.requested_actions.join(", "))).child(Label::new(label("In a separate trusted terminal on this host, run agent-hub --remote-access and check the profile, path and permissions.")))
                        .child(Label::new(format!("agent-hub --remote-access approve {request}")))
                        .child(Label::new(format!("agent-hub --remote-access deny {request}")));
                    }
                }
            } else {
                body=body.child(Label::new(label("Check AI settings, project trust and the SSH host key. Open a new verified SSH session in Ferron.")));
            }
        } else {
            body = body.child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("choose-profile", label("Select Hub profile"))
                            .disabled(phase == Phase::Forgetting)
                            .on_click(cx.listener(|this, _, _, cx| this.choose(cx))),
                    )
                    .when_some(self.profile.as_ref(), |row, profile| {
                        row.child(Label::new(profile.display().to_string()).truncate())
                    }),
            );
        }
        body = body.child(Label::new(label(
            if !remote && !allowed && self.path.is_some() && self.profile.is_some() {
                "Check AI settings, project trust and profile location."
            } else {
                message
            },
        )));
        if phase == Phase::Incompatible {
            body=body.child(Label::new(label(if remote {
                "Hub actions are unavailable. Update Agent Hub on the SSH host, then reconnect here. Active tasks are not stopped."
            } else {
                "Hub actions are unavailable. Update Agent Hub in Ferron settings or choose a compatible executable, then reconnect. Active tasks are not stopped."
            })).color(Color::Warning));
        }
        if self.profile_error {
            body = body.child(
                Label::new(label(
                    "Could not select the Hub profile. The previous selection is unchanged.",
                ))
                .color(Color::Error),
            );
        }
        let mut stops = Vec::new();
        let mut actions = h_flex().gap_2().flex_wrap();
        if matches!(
            phase,
            Phase::Ready | Phase::Connecting | Phase::Pending | Phase::Stale
        ) {
            stops.push(self.disconnect_focus.clone());
            actions = actions.child(
                Button::new("disconnect", label("Disconnect"))
                    .track_focus(&self.disconnect_focus)
                    .toggle_state(self.disconnect_focus.is_focused(window))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(session) = &mut this.session {
                            session.disconnect()
                        }
                        cx.notify();
                    })),
            );
        } else if remote {
            if cfg!(windows)
                && let Some((selection, _)) = self.permission(cx)
                && self.direct_ssh.as_ref() != Some(&selection)
            {
                actions = actions.child(
                    Button::new(
                        "direct-ssh",
                        label("Allow separate pinned SSH connections for this project"),
                    )
                    .track_focus(&self.connect_focus)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this
                            .permission(cx)
                            .is_some_and(|(current, _)| current == selection)
                        {
                            this.direct_ssh = Some(selection.clone());
                            cx.notify();
                        }
                    })),
                );
            } else if allowed && phase != Phase::Forgetting {
                let prior = self.session.as_ref().and_then(Session::remote_access);
                let focus = if prior.is_some() {
                    &self.restore_focus
                } else {
                    &self.connect_focus
                };
                stops.push(focus.clone());
                if let Some((profile, rights)) = &prior {
                    body = body
                        .child(Label::new(profile.clone()))
                        .child(Label::new(rights.join(", ")));
                }
                actions = actions.child(
                    Button::new(
                        if prior.is_some() {
                            "restore-ssh"
                        } else {
                            "ssh-hub"
                        },
                        label(if prior.is_some() {
                            "Restore previously approved SSH permissions"
                        } else {
                            "Trust this SSH host and request read access"
                        }),
                    )
                    .track_focus(focus)
                    .toggle_state(focus.is_focused(window))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.failed = this.connect(false, None, AccessScope::Read, cx).is_err();
                        cx.notify();
                    })),
                );
            }
        } else if phase != Phase::Forgetting {
            let candidate = if !cfg!(target_os = "linux") && allowed && offer_start(phase, false) {
                discover(
                    self.settings.binary.as_deref().map(Path::new),
                    &self.roots(cx),
                )
                .ok()
            } else {
                None
            };
            if let Some(program) = &candidate {
                body = body
                    .child(Label::new(program.path().display().to_string()).color(Color::Muted));
            }
            for (start, text) in [
                (
                    false,
                    if phase == Phase::Incompatible {
                        "Reconnect to running Hub"
                    } else if phase == Phase::ProfileChanged {
                        "Request fresh access"
                    } else {
                        "Connect to running Hub"
                    },
                ),
                (true, "Trust and start Hub"),
            ] {
                if start
                    && ((if cfg!(target_os = "linux") {
                        self.settings.binary.is_none()
                    } else {
                        candidate.is_none()
                    }) || !offer_start(phase, cfg!(target_os = "linux")))
                {
                    continue;
                }
                let approved = candidate.clone();
                actions =
                    actions.child(Button::new(text, label(text)).disabled(!allowed).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.failed = this
                                .connect(start, approved.as_ref(), AccessScope::Read, cx)
                                .is_err();
                            cx.notify();
                        }),
                    ));
            }
            if let Some(binary) = &self.settings.binary {
                body = body.child(Label::new(binary.clone()).color(Color::Muted).truncate());
            }
        }
        if self.session.as_ref().is_some_and(Session::has_binding)
            && !matches!(phase, Phase::Forgetting | Phase::ProfileChanged)
        {
            stops.push(self.forget_focus.clone());
            actions = actions.child(
                Button::new("forget", label("Forget connection"))
                    .track_focus(&self.forget_focus)
                    .toggle_state(self.forget_focus.is_focused(window))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.profile_picker = None;
                        let access = this
                            .permission(cx)
                            .map(|(_, access)| access)
                            .unwrap_or_default();
                        if let Some(session) = &mut this.session {
                            this.context_drafts.clear();
                            this.pending_creation = None;
                            session.forget(access)
                        }
                        cx.notify();
                    })),
            );
        }
        if self.revoke_unconfirmed {
            body = body.child(
                Label::new(label(
                    "Binding removed locally. Verify revocation in Agent Hub.",
                ))
                .color(Color::Warning),
            );
        }
        if remote {
            body = body.capture_key_down(move |event, window, cx| {
                let stroke = &event.keystroke;
                if stroke.key == "tab"
                    && !stroke.modifiers.control
                    && !stroke.modifiers.alt
                    && !stroke.modifiers.platform
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    let current = stops.iter().position(|handle| handle.is_focused(window));
                    let next = if stroke.modifiers.shift {
                        current
                            .and_then(|index| index.checked_sub(1))
                            .and_then(|index| stops.get(index))
                            .or_else(|| stops.last())
                    } else {
                        current
                            .and_then(|index| stops.get(index + 1))
                            .or_else(|| stops.first())
                    };
                    if let Some(handle) = next {
                        window.focus(handle, cx);
                    }
                }
            });
        }
        body = body.child(actions);
        if let Some(snapshot) = state.and_then(|state| state.snapshot) {
            let view = &snapshot.view;
            body = body
                .child(
                    Label::new(format!(
                        "{} · {}",
                        label("Selected folder"),
                        snapshot.project.actual_root
                    ))
                    .color(Color::Muted),
                )
                .child(Label::new(format!(
                    "{} · {}",
                    label(if snapshot.interactions && !snapshot.messages {
                        "Read, write and decisions"
                    } else if snapshot.interactions {
                        "Read, write, messages and decisions"
                    } else if snapshot.messages {
                        "Read, write and messages"
                    } else if snapshot.writable {
                        "Read and write"
                    } else {
                        "Hub project with read access"
                    }),
                    snapshot.project.canonical_root
                )))
                .child(Label::new(format!(
                    "{} · {}",
                    label("Tasks"),
                    view.tasks.len()
                )))
                .child(
                    v_flex().id("hub-tasks").overflow_y_scroll().children(
                        view.tasks
                            .iter()
                            .map(|task| Label::new(task.title.clone()).truncate()),
                    ),
                );
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pending_revoke_rejects_an_open_picker_result() -> anyhow::Result<()> {
        let mut profile = Some(PathBuf::from("/profile/a"));
        let choice = || Ok(Some(vec![PathBuf::from("/profile/b")]));
        assert!(!update_profile(
            &mut profile,
            Some(Phase::Forgetting),
            choice()
        )?);
        assert_eq!(profile.as_deref(), Some(Path::new("/profile/a")));
        assert!(update_profile(
            &mut profile,
            Some(Phase::Revoked),
            choice()
        )?);
        Ok(())
    }

    #[test]
    fn profile_change_requires_a_different_successful_selection() -> anyhow::Result<()> {
        let first = PathBuf::from("/profile/a");
        let next = PathBuf::from("/profile/b");
        let mut profile = Some(first.clone());
        assert!(!update_profile(&mut profile, None, Ok(None))?);
        assert!(update_profile(&mut profile, None, Err(anyhow::anyhow!("Picker failed"))).is_err());
        assert!(!update_profile(
            &mut profile,
            None,
            Ok(Some(vec![first.clone()]))
        )?);
        assert_eq!(profile, Some(first));
        assert!(update_profile(
            &mut profile,
            None,
            Ok(Some(vec![next.clone()]))
        )?);
        assert_eq!(profile, Some(next));
        Ok(())
    }
}
