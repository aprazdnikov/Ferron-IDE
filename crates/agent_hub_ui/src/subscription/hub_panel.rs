use super::{Subscription, config, panel, phase_label};
use crate::{ConnectProject, TogglePanel};
use agent_hub::client::agent_hub::{AccessScope, Decision, Phase, Snapshot, View};
use db::kvp::KeyValueStore;
use gpui::{Action, Entity, EventEmitter, FocusHandle, Focusable};
use settings::{DockSide, Settings, SettingsStore, UiLanguage};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    HideStatusItem, ItemHandle, StatusItemView, Workspace,
    dock::{DockPosition, Panel, PanelEvent, PanelSizeState},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Running,
    Pending,
    Ready,
    Teams,
    Automation,
}

impl Filter {
    const COUNTERS: [Self; 3] = [Self::Running, Self::Pending, Self::Ready];

    #[cfg(not(target_os = "linux"))]
    const ALL: [Self; 3] = Self::COUNTERS;
    #[cfg(target_os = "linux")]
    const ALL: [Self; 5] = [
        Self::Running,
        Self::Pending,
        Self::Ready,
        Self::Teams,
        Self::Automation,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Running => "Running tasks",
            Self::Pending => "Pending decisions",
            Self::Ready => "Ready results",
            Self::Teams => "Teams",
            Self::Automation => "GitLab",
        }
    }

    fn icon(self) -> Icon {
        let (icon, color) = match self {
            Self::Running => (IconName::PlayFilled, Color::Accent),
            Self::Pending => (IconName::CircleHelp, Color::Warning),
            Self::Teams | Self::Automation => (IconName::ListTodo, Color::Accent),
            Self::Ready => (IconName::CheckDouble, Color::Success),
        };
        Icon::new(icon).size(IconSize::Small).color(color)
    }

    fn button(self, count: usize, cx: &App) -> Button {
        let title = UiLanguage::label(cx, self.title());
        if matches!(self, Self::Teams | Self::Automation) {
            return Button::new(self.title(), title);
        }
        Button::new(self.title(), count.to_string())
            .start_icon(self.icon())
            .tooltip(Tooltip::text(format!("Agent Hub · {title}")))
    }
}

struct Row<'a> {
    title: &'a str,
    task: &'a str,
    detail: &'static str,
    run: Option<u32>,
}

#[derive(Default)]
struct Lists<'a> {
    running: Vec<Row<'a>>,
    pending: Vec<Row<'a>>,
    ready: Vec<Row<'a>>,
}

impl<'a> Lists<'a> {
    fn new(view: &'a View) -> Self {
        let mut lists = Self::default();
        let titles: HashMap<_, _> = view
            .tasks
            .iter()
            .map(|card| (card.task_id.as_str(), card.title.as_str()))
            .collect();
        let mut active = HashSet::new();
        for entry in &view.active {
            if active.insert(&entry.task_id) {
                lists.running.push(Row {
                    title: titles
                        .get(entry.task_id.as_str())
                        .copied()
                        .unwrap_or(&entry.task_id),
                    task: &entry.task_id,
                    detail: if entry.run.is_none() {
                        "Preparing run"
                    } else {
                        "In progress"
                    },
                    run: entry.run.map(|run| run.get()),
                });
            }
        }
        let mut requests = HashSet::new();
        for entry in &view.pending {
            if requests.insert(&entry.request_id) {
                lists.pending.push(Row {
                    title: titles
                        .get(entry.task_id.as_str())
                        .copied()
                        .unwrap_or(&entry.task_id),
                    task: &entry.task_id,
                    detail: match entry.kind {
                        Decision::Question => "Agent question",
                        Decision::Approval => "Permission request",
                        Decision::Unknown => "Pending decisions",
                    },
                    run: None,
                });
            }
        }
        let mut latest = HashMap::new();
        for attempt in &view.results {
            let last = latest.entry(&attempt.task_id).or_insert(attempt);
            if attempt.run > last.run {
                *last = attempt;
            }
        }
        for card in &view.tasks {
            if !card.archived
                && !active.contains(&card.task_id)
                && let Some(last) = latest.get(&card.task_id)
                && !view.queue.iter().any(|entry| entry.task_id == card.task_id)
                && super::alerts::ready(card, last.state)
            {
                lists.ready.push(Row {
                    title: &card.title,
                    task: &card.task_id,
                    detail: "Completed",
                    run: Some(last.run.get()),
                });
            }
        }
        lists
    }

    fn rows(&self, filter: Filter) -> &[Row<'a>] {
        match filter {
            Filter::Running => &self.running,
            Filter::Pending => &self.pending,
            Filter::Ready => &self.ready,
            Filter::Teams | Filter::Automation => &[],
        }
    }
}

pub(crate) fn enabled(cx: &App) -> bool {
    config(cx).enabled == Some(true) && !project::DisableAiSettings::get_global(cx).disable_ai
}

impl Subscription {
    fn can_request_messages(&self, cx: &App) -> bool {
        cfg!(target_os = "linux")
            || (cfg!(any(target_os = "macos", windows)) && self.project.read(cx).is_remote())
    }

    fn can_request_write(&self, cx: &App) -> bool {
        enabled(cx)
            && self.permission(cx).is_some_and(|(selection, _)| {
                !cfg!(windows)
                    || selection.machine == "local"
                    || self.direct_ssh.as_ref() == Some(&selection)
            })
            && self.session.as_ref().is_none_or(|session| {
                !session.has_binding()
                    && !matches!(
                        session.state().phase,
                        Phase::Ready
                            | Phase::Connecting
                            | Phase::Pending
                            | Phase::Stale
                            | Phase::Forgetting
                    )
            })
    }

    pub(crate) fn current(&self, cx: &App) -> Result<Arc<Snapshot>, &'static str> {
        if !enabled(cx) {
            return Err("AI or Agent Hub is disabled");
        }
        if self.failed {
            return Err(phase_label(Phase::Failed));
        }
        let session = self
            .session
            .as_ref()
            .ok_or(phase_label(Phase::Disconnected))?;
        if self
            .permission(cx)
            .is_none_or(|(selection, _)| session.selection() != &selection)
        {
            return Err(phase_label(Phase::Disconnected));
        }
        let state = session.state();
        if state.phase != Phase::Ready {
            if state.phase == Phase::Pending && session.selection().machine != "local" {
                return Err("Waiting for approval in the trusted SSH terminal…");
            }
            return Err(phase_label(state.phase));
        }
        state.snapshot.ok_or(phase_label(Phase::Connecting))
    }
}

use super::task_board::SelectionAction;

fn attach_selection(
    workspace: &mut Workspace,
    action: SelectionAction,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if enabled(cx)
        && let Some(panel) = workspace.focus_panel::<HubPanel>(window, cx)
    {
        // Reading the active editor requires the workspace update to have finished.
        window.defer(cx, move |window, cx| {
            panel.update(cx, |panel, cx| {
                panel.overview = false;
                panel.local_context_unavailable =
                    panel.live.is_none() && panel.source.read(cx).project.read(cx).is_remote();
                if let Some((_, board)) = &panel.live {
                    board.update(cx, |board, cx| board.attach_selection(action, window, cx));
                }
                cx.notify();
            });
        });
    }
}

fn sync_panel(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some(hub) = workspace.panel::<HubPanel>(cx) {
        if !enabled(cx) {
            workspace.remove_panel(&hub, window, cx);
            super::alerts::remove(cx.entity_id(), cx);
        }
        return;
    }
    if !enabled(cx) {
        return;
    }
    let source = panel(cx.entity(), workspace, cx);
    let hub = cx.new(|cx| {
        cx.observe(&source, |_, _, cx| cx.notify()).detach();
        let focus = cx.focus_handle();
        let keys = cx.listener(
            |this: &mut HubPanel, event: &gpui::KeystrokeEvent, window, cx| {
                if this.overview
                    && this.focus.is_focused(window)
                    && !event.keystroke.modifiers.modified()
                {
                    let offset = match event.keystroke.key.as_str() {
                        "up" | "left" => Some(Filter::ALL.len() - 1),
                        "down" | "right" => Some(1),
                        _ => None,
                    };
                    if let Some(offset) = offset
                        && let Some(current) =
                            Filter::ALL.iter().position(|filter| *filter == this.filter)
                        && let Some(next) = Filter::ALL.get((current + offset) % Filter::ALL.len())
                    {
                        this.filter = *next;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                if !this.focus.contains_focused(window, cx)
                    || this.testing()
                    || !this.source.read(cx).can_request_write(cx)
                {
                    return;
                }
                let key = &event.keystroke;
                let modifiers = key.modifiers;
                if modifiers.alt || modifiers.control || modifiers.platform || modifiers.function {
                    return;
                }
                match key.key.as_str() {
                    "tab" => {
                        let grants: &[&FocusHandle] =
                            if this.source.read(cx).can_request_messages(cx) {
                                &[&this.grant, &this.message_grant, &this.decision_grant]
                            } else {
                                &[&this.grant, &this.decision_grant]
                            };
                        let current = grants.iter().position(|grant| grant.is_focused(window));
                        let next = if modifiers.shift {
                            (current.unwrap_or(0) + grants.len() - 1) % grants.len()
                        } else {
                            current.map_or(0, |index| (index + 1) % grants.len())
                        };
                        if let Some(grant) = grants.get(next) {
                            grant.focus(window, cx)
                        }
                    }
                    "enter" if this.decision_grant.is_focused(window) => {
                        this.request_write(AccessScope::WriteWithDecisions, window, cx)
                    }
                    "enter"
                        if this.source.read(cx).can_request_messages(cx)
                            && this.message_grant.is_focused(window) =>
                    {
                        this.request_write(AccessScope::WriteWithMessages, window, cx)
                    }
                    "enter" if this.grant.is_focused(window) => {
                        this.request_write(AccessScope::Write, window, cx)
                    }
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            },
        );
        HubPanel {
            grant: cx.focus_handle(),
            message_grant: cx.focus_handle(),
            decision_grant: cx.focus_handle(),
            _keys: cx.intercept_keystrokes(keys),
            live: None,
            suspended: None,
            overview: false,
            local_context_unavailable: false,
            #[cfg(feature = "test-client")]
            board: (std::env::var("FERRON_HUB_TEST_CLIENT").as_deref() == Ok("1"))
                .then(|| cx.new(|cx| crate::task::Board::new(focus.clone(), window, cx))),
            source: source.clone(),
            focus,
            filter: Filter::Running,
            teams: None,
            automation: None,
            automation_receipts: Default::default(),
            receipts: Default::default(),
        }
    });
    workspace.add_panel(hub, window, cx);
}

pub fn register(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let source = panel(cx.entity(), workspace, cx);
    sync_panel(workspace, window, cx);
    cx.observe_global_in::<SettingsStore>(window, sync_panel)
        .detach();

    let panel_visible = move |workspace: &Workspace, window: &Window, cx: &App| {
        let Some(hub) = workspace.panel::<HubPanel>(cx) else {
            return false;
        };
        let panel_id = hub.entity_id();
        window.is_window_active()
            && workspace.all_docks().iter().any(|dock| {
                dock.read(cx)
                    .visible_panel()
                    .is_some_and(|panel| panel.panel_id() == panel_id)
            })
    };
    cx.observe_window_activation(window, move |workspace, window, cx| {
        super::alerts::visibility(cx.entity_id(), panel_visible(workspace, window, cx), cx);
    })
    .detach();
    for dock in workspace.all_docks() {
        cx.observe_in(dock, window, move |workspace, _, window, cx| {
            super::alerts::visibility(cx.entity_id(), panel_visible(workspace, window, cx), cx);
        })
        .detach();
    }
    cx.observe_in(&source, window, move |workspace, source, window, cx| {
        super::alerts::update(&source, panel_visible(workspace, window, cx), cx);
    })
    .detach();

    if cfg!(target_os = "linux") {
        workspace.register_action(|workspace, _: &editor::AddSelectionToTask, window, cx| {
            attach_selection(workspace, SelectionAction::Add, window, cx);
        });
        workspace.register_action(
            |workspace, sources: &workspace::ferron::HubSources, window, cx| {
                if enabled(cx)
                    && let Some(panel) = workspace.focus_panel::<HubPanel>(window, cx)
                {
                    let sources = sources.clone();
                    window.defer(cx, move |window, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.overview = false;
                            panel.local_context_unavailable = panel.live.is_none()
                                && panel.source.read(cx).project.read(cx).is_remote();
                            if let Some((_, board)) = &panel.live {
                                board.update(cx, |board, cx| {
                                    board.attach_sources(sources, window, cx);
                                    cx.notify();
                                });
                            }
                            cx.notify();
                        })
                    });
                }
            },
        );
        workspace.register_action(|workspace, _: &editor::ExplainCurrentLine, window, cx| {
            if enabled(cx)
                && let Some(editor) = workspace.active_item_as::<editor::Editor>(cx)
                && editor.update(cx, |editor, cx| editor.select_hub_source(false, window, cx))
            {
                attach_selection(workspace, SelectionAction::Explain, window, cx);
            }
        });
        workspace.register_action(|workspace, _: &editor::ExplainCurrentSymbol, window, cx| {
            if enabled(cx)
                && let Some(editor) = workspace.active_item_as::<editor::Editor>(cx)
                && editor.update(cx, |editor, cx| editor.select_hub_source(true, window, cx))
            {
                attach_selection(workspace, SelectionAction::Explain, window, cx);
            }
        });
        workspace.register_action(|workspace, _: &editor::ExplainSelection, window, cx| {
            attach_selection(workspace, SelectionAction::Explain, window, cx);
        });
        workspace.register_action(|workspace, _: &editor::FindErrorsInSelection, window, cx| {
            attach_selection(workspace, SelectionAction::FindErrors, window, cx);
        });
        workspace.register_action(|workspace, _: &editor::RefactorSelection, window, cx| {
            attach_selection(workspace, SelectionAction::Refactor, window, cx);
        });
        workspace.register_action(|workspace, _: &editor::TestSelection, window, cx| {
            attach_selection(workspace, SelectionAction::Test, window, cx);
        });
        workspace.register_action(|workspace, _: &editor::DocumentSelection, window, cx| {
            attach_selection(workspace, SelectionAction::Document, window, cx);
        });
        workspace.register_action(|workspace, _: &editor::ReviewSelection, window, cx| {
            attach_selection(workspace, SelectionAction::Review, window, cx);
        });
        workspace.register_action(
            |workspace, action: &agent_hub::client::acp::ShowTask, window, cx| {
                if let Some(panel) = workspace.panel::<HubPanel>(cx)
                    && action.0.chat.check().is_ok()
                {
                    workspace.focus_panel::<HubPanel>(window, cx);
                    if let Some((_, board)) = &panel.read(cx).live.clone() {
                        board.update(cx, |board, cx| {
                            board.show_chat_task(&action.0.chat, window, cx)
                        });
                    }
                }
            },
        );
    }
    workspace.register_action(|workspace, _: &TogglePanel, window, cx| {
        workspace.toggle_panel_focus::<HubPanel>(window, cx);
    });
    let counters = cx.new(|cx| {
        cx.observe(&source, |_, _, cx| cx.notify()).detach();
        Counters(source)
    });
    workspace
        .status_bar()
        .update(cx, |bar, cx| bar.add_right_item(counters, window, cx));
}

pub(super) struct HubPanel {
    automation: Option<Entity<super::automation::Tab>>,
    automation_receipts: agent_hub::client::automation::Receipts,
    grant: FocusHandle,
    message_grant: FocusHandle,
    decision_grant: FocusHandle,
    _keys: gpui::Subscription,
    overview: bool,
    local_context_unavailable: bool,
    suspended: Option<Entity<super::task_board::Board>>,
    live: Option<(uuid::Uuid, Entity<super::task_board::Board>)>,
    #[cfg(feature = "test-client")]
    board: Option<Entity<crate::task::Board>>,
    source: Entity<Subscription>,
    focus: FocusHandle,
    filter: Filter,
    teams: Option<Entity<super::teams::Tab>>,
    receipts: agent_hub::client::teams::Receipts,
}

impl HubPanel {
    pub(super) fn import_ci(
        &mut self,
        id: uuid::Uuid,
        draft: &agent_hub::client::automation::Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some((session, board)) = &self.live
            && *session == id
            && board.update(cx, |board, cx| board.open_ci(draft, window, cx))
        {
            self.overview = false;
            cx.notify();
            return true;
        }
        false
    }

    fn request_write(&mut self, scope: AccessScope, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.read(cx).can_request_write(cx) {
            self.focus.focus(window, cx);
            self.source.update(cx, |source, cx| {
                source.failed = source.connect(false, None, scope, cx).is_err();
                cx.notify();
            });
        }
    }

    fn testing(&self) -> bool {
        #[cfg(feature = "test-client")]
        {
            self.board.is_some()
        }
        #[cfg(not(feature = "test-client"))]
        {
            false
        }
    }
}

impl Focusable for HubPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl EventEmitter<PanelEvent> for HubPanel {}
const LAST_SIZE: &str = "agent_hub_panel_size";

impl Panel for HubPanel {
    fn persistent_name() -> &'static str {
        "Agent Hub"
    }
    fn panel_key() -> &'static str {
        "AgentHubPanel"
    }
    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match cx
            .global::<SettingsStore>()
            .merged_settings()
            .agent_hub_dock
        {
            Some(DockSide::Left) => DockPosition::Left,
            _ => DockPosition::Right,
        }
    }
    fn position_is_valid(&self, position: DockPosition) -> bool {
        position != DockPosition::Bottom
    }
    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.source.read(cx).project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings.agent_hub_dock = Some(if position == DockPosition::Left {
                DockSide::Left
            } else {
                DockSide::Right
            });
        });
    }
    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(320.)
    }
    // A window opened from paths can get a new workspace ID. The dock overrides
    // this fallback whenever it has a size for the specific workspace.
    fn initial_size_state(&self, _: &Window, cx: &App) -> PanelSizeState {
        KeyValueStore::global(cx)
            .read_kvp(LAST_SIZE)
            .log_err()
            .flatten()
            .and_then(|value| serde_json::from_str(&value).log_err())
            .unwrap_or_default()
    }

    fn size_state_changed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let owner = self.source.read(cx).owner.clone();
        cx.defer(move |cx| {
            let Some(size) = owner
                .upgrade()
                .and_then(|owner| owner.read(cx).panel_size_state::<HubPanel>(cx))
            else {
                return;
            };
            let store = KeyValueStore::global(cx);
            db::write_and_log(cx, move || async move {
                store
                    .write_kvp(LAST_SIZE.into(), serde_json::to_string(&size)?)
                    .await
            });
        });
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        enabled(cx).then_some(IconName::ListTodo)
    }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Agent Hub")
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(TogglePanel)
    }
    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = &self.teams {
            tab.update(cx, |tab, _| tab.visibility(active));
        }
    }
    fn activation_priority(&self) -> u32 {
        12
    }
}

impl Render for HubPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let source = self.source.read(cx);
        let owner = source.owner.clone();
        let label = |text| UiLanguage::label(cx, text);
        let mut body = v_flex()
            .size_full()
            .track_focus(&self.focus)
            .key_context("AgentHubPanel")
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| {
                if this.testing() {
                    cx.propagate();
                    return;
                }
                this.filter = match this.filter {
                    Filter::Running => Filter::Pending,
                    Filter::Pending => Filter::Ready,
                    Filter::Ready if !cfg!(target_os = "linux") => Filter::Running,
                    Filter::Ready => Filter::Teams,
                    Filter::Teams => Filter::Automation,
                    Filter::Automation => Filter::Running,
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                if this.testing() {
                    cx.propagate();
                    return;
                }
                this.filter = match this.filter {
                    Filter::Running if !cfg!(target_os = "linux") => Filter::Ready,
                    Filter::Running => Filter::Automation,
                    Filter::Automation => Filter::Teams,
                    Filter::Teams => Filter::Ready,
                    Filter::Pending => Filter::Running,
                    Filter::Ready => Filter::Pending,
                };
                cx.notify();
            }))
            .on_action(move |_: &menu::Cancel, window, cx| {
                if let Some(owner) = owner.upgrade() {
                    owner
                        .read(cx)
                        .active_pane()
                        .read(cx)
                        .focus_handle(cx)
                        .focus(window, cx);
                }
            })
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .child(Icon::new(IconName::ListTodo).color(Color::Accent))
                    .child(Label::new("Agent Hub").weight(gpui::FontWeight::SEMIBOLD))
                    .child(div().flex_1())
                    .when(
                        enabled(cx)
                            && source
                                .session
                                .as_ref()
                                .and_then(|session| session.state().welcome)
                                .map_or(cfg!(target_os = "linux"), |welcome| {
                                    !agent_hub::client::connection::restricted_execution(&welcome)
                                        || agent_hub::client::connection::summary_review(&welcome)
                                })
                            && source.project.read(cx).is_local()
                            && source.working_selection(cx).is_some(),
                        |header| {
                            header.child(Button::new("review-hub", label("Saved result")).on_click(
                                |_, window, cx| {
                                    window.dispatch_action(Box::new(crate::review::OpenReview), cx)
                                },
                            ))
                        },
                    )
                    .when(enabled(cx) && !self.testing(), |header| {
                        header.child(
                            IconButton::new("manage-hub", IconName::Settings)
                                .tooltip(Tooltip::text(label("Connection")))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(ConnectProject), cx)
                                }),
                        )
                    }),
            );
        #[cfg(feature = "test-client")]
        if let Some(board) = &self.board
            && enabled(cx)
        {
            return body.child(board.clone());
        }
        if self.local_context_unavailable && source.project.read(cx).is_remote() {
            if source.current(cx).is_ok_and(|snapshot| snapshot.writable) {
                self.local_context_unavailable = false;
            } else {
                body=body.child(Label::new(label("Local Git actions and editor context are unavailable over SSH. Enter the instructions directly in the remote task.")).color(Color::Warning));
            }
        }
        if let Some((selection, _)) = source.permission(cx)
            && selection.machine != "local"
            && let Some(session) = &source.session
            && session.selection() == &selection
        {
            let state = session.state();
            if state.phase == Phase::Ready || state.phase == Phase::Pending {
                body = body
                    .child(Label::new(selection.machine.clone()))
                    .child(Label::new(selection.canonical_root.display().to_string()));
                if let Some(profile) = state.welcome.as_ref().and_then(|w| {
                    w.capabilities
                        .iter()
                        .find(|c| c.starts_with("remote.profile."))
                }) {
                    body = body.child(Label::new(profile.clone()));
                }
                for (id, rights) in state.requests {
                    body=body.child(Label::new(label("Waiting for approval in the trusted SSH terminal…")))
                    .child(Label::new(rights.join(", ")))
                    .child(Label::new(label("In a separate trusted terminal on this host, run agent-hub --remote-access and check the profile, path and permissions.")))
                    .child(Label::new(format!("agent-hub --remote-access approve {id}")));
                }
            }
        }
        let snapshot = match source.current(cx) {
            Ok(snapshot) => snapshot,
            Err(reason) => {
                self.teams = None;
                self.automation = None;
                let state = source.session.as_ref().map(|session| session.state());
                // Owner replacement also reports Revoked. Keep the opaque operation until
                // both access grants are renewed against the original physical checkout.
                if !enabled(cx)
                    || source.permission(cx).is_none()
                    || matches!(
                        state.as_ref().map(|state| state.phase),
                        Some(
                            Phase::ProfileChanged
                                | Phase::ProjectMismatch
                                | Phase::Forgetting
                                | Phase::RevokeFailed
                        )
                    )
                {
                    self.suspended = None;
                    self.live = None;
                } else if self
                    .live
                    .as_ref()
                    .is_some_and(|(_, board)| board.read(cx).git_pending())
                {
                    self.suspended = self.live.take().map(|(_, board)| board);
                }
                if !matches!(
                    state.as_ref().map(|state| state.phase),
                    Some(
                        Phase::Connecting
                            | Phase::Stale
                            | Phase::Disconnected
                            | Phase::TimedOut
                            | Phase::Failed
                    )
                ) {
                    self.live = None;
                    self.overview = false;
                }
                let mut info = v_flex()
                    .p_3()
                    .gap_2()
                    .child(Label::new(label(reason)).color(Color::Muted));
                if source.project.read(cx).is_remote()
                    && let Some((selection, _)) = source.permission(cx)
                {
                    info = info
                        .child(Label::new(selection.machine))
                        .child(Label::new(selection.profile));
                    if let Some(state) = &state
                        && state.request.is_some()
                    {
                        info =
                            info.child(Label::new(selection.canonical_root.display().to_string()));
                        if let Some(profile) = state.welcome.as_ref().and_then(|welcome| {
                            welcome
                                .capabilities
                                .iter()
                                .find(|cap| cap.starts_with("remote.profile."))
                        }) {
                            info = info.child(Label::new(profile.clone()));
                        }
                    }
                    if let Some(state) = &state
                        && let Some(id) = &state.request
                    {
                        info=info.child(Label::new(state.requested_actions.join(", ")))
                            .child(Label::new(label("In a separate trusted terminal on this host, run agent-hub --remote-access and check the profile, path and permissions.")))
                            .child(Label::new(format!("agent-hub --remote-access approve {id}")));
                    }
                }
                if source.can_request_write(cx)
                    && let Some((selection, _)) = source.permission(cx)
                {
                    info = info
                        .child(Label::new(selection.canonical_root.display().to_string()))
                        .child(
                            Button::new("request-write", label("Request read and write access"))
                                .track_focus(&self.grant)
                                .toggle_state(self.grant.is_focused(window))
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.request_write(AccessScope::Write, window, cx)
                                })),
                        )
                        .when(source.can_request_messages(cx), |row| {
                            row.child(
                                Button::new(
                                    "request-messages",
                                    label("Request write access with messages"),
                                )
                                .track_focus(&self.message_grant)
                                .toggle_state(self.message_grant.is_focused(window))
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.request_write(
                                            AccessScope::WriteWithMessages,
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            )
                        })
                        .child(
                            Button::new(
                                "request-decisions",
                                label(if cfg!(target_os = "linux") {
                                    "Write, messages and decisions"
                                } else {
                                    "Read, write and decisions"
                                }),
                            )
                            .track_focus(&self.decision_grant)
                            .toggle_state(self.decision_grant.is_focused(window))
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.request_write(AccessScope::WriteWithDecisions, window, cx)
                                },
                            )),
                        );
                }
                return body.child(info);
            }
        };
        if snapshot.writable {
            if self
                .live
                .as_ref()
                .is_none_or(|(id, _)| *id != snapshot.session_id)
            {
                let prior = self
                    .suspended
                    .take()
                    .or_else(|| self.live.take().map(|(_, board)| board));
                if let Some(board) = prior.as_ref().filter(|board| board.read(cx).git_in_flight) {
                    cx.observe(board, |_, _, cx| cx.notify()).detach();
                    self.suspended = prior;
                    return body;
                }
                let board = cx.new(|cx| {
                    super::task_board::Board::new(
                        self.source.clone(),
                        self.focus.clone(),
                        snapshot.session_id,
                        window,
                        cx,
                    )
                });
                if let Some(prior) = prior {
                    board.update(cx, |board, cx| board.restore_git(&prior, &snapshot, cx));
                }
                self.live = Some((snapshot.session_id, board));
            }
            if !self.overview
                && let Some((_, board)) = &self.live
            {
                return body.child(board.clone());
            }
        } else {
            if self
                .live
                .as_ref()
                .is_some_and(|(_, board)| board.read(cx).git_pending())
            {
                self.suspended = self.live.take().map(|(_, board)| board);
            }
            self.live = None;
            self.overview = false;
        }
        let language = UiLanguage::current(cx);
        let label = |text: &'static str| language.translate(text);
        let lists = Lists::new(&snapshot.view);
        let rows = lists.rows(self.filter);
        body = body
            .child(
                v_flex()
                    .px_3()
                    .pb_2()
                    .gap_2()
                    .child(
                        Label::new(snapshot.project.actual_root.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .child(h_flex().flex_wrap().justify_between().gap_1().children(
                        Filter::ALL.map(|filter| {
                            filter
                                .button(lists.rows(filter).len(), cx)
                                .toggle_state(self.filter == filter)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.filter = filter;
                                    cx.notify();
                                }))
                        }),
                    )),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .px_3()
                    .py_2()
                    .child(
                        Label::new(label(self.filter.title())).weight(gpui::FontWeight::SEMIBOLD),
                    ),
            );
        let mut list = v_flex()
            .id(self.filter.title())
            .flex_1()
            .overflow_y_scroll()
            .px_3()
            .gap_2();
        if self.filter == Filter::Teams {
            if self
                .teams
                .as_ref()
                .is_none_or(|tab| tab.read(cx).session_id != snapshot.session_id)
            {
                let source = self.source.clone();
                self.teams = Some(cx.new(|cx| {
                    super::teams::Tab::new(source, snapshot.session_id, self.receipts.clone(), cx)
                }));
            }
            list = list.children(self.teams.clone());
        } else if self.filter == Filter::Automation {
            if self
                .automation
                .as_ref()
                .is_none_or(|tab| tab.read(cx).session_id != snapshot.session_id)
            {
                let parent = cx.weak_entity();
                self.automation = Some(cx.new(|cx| {
                    super::automation::Tab::new(
                        self.source.clone(),
                        snapshot.session_id,
                        self.automation_receipts.clone(),
                        parent,
                        cx,
                    )
                }));
            }
            list = list.children(self.automation.clone());
        } else if rows.is_empty() {
            list = list.child(Label::new(label("No items in this list")).color(Color::Muted));
        }
        for row in rows {
            let mut description = format!("#{} · {}", row.task, label(row.detail));
            if let Some(run) = row.run {
                description.push_str(&format!(" · {} {run}", label("Attempt")));
            }
            list = list.child(
                v_flex()
                    .flex_none()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border_variant)
                    .bg(cx.theme().colors().element_background)
                    .p_2()
                    .gap_1()
                    .child(Label::new(row.title.to_owned()).truncate())
                    .child(
                        Label::new(description)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            );
        }
        if snapshot.writable {
            list = list.child(Button::new("manage-tasks", label("Manage tasks")).on_click(
                cx.listener(|this, _, window, cx| {
                    this.overview = false;
                    if let Some((_, board)) = &this.live {
                        board.update(cx, |board, _| board.overview = false);
                    }
                    this.focus.focus(window, cx);
                    cx.notify();
                }),
            ));
        } else if self.filter != Filter::Automation && self.filter != Filter::Teams {
            list = list.child(
                Label::new(label(
                    "Forget the read connection before requesting write access.",
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            );
        }
        body.child(list)
    }
}

struct Counters(Entity<Subscription>);
impl StatusItemView for Counters {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }
    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}
impl Render for Counters {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let source = self.0.read(cx);
        let Ok(snapshot) = source.current(cx) else {
            return h_flex();
        };
        let lists = Lists::new(&snapshot.view);
        let writable = snapshot.writable;
        h_flex().children(Filter::COUNTERS.map(|filter| {
            let owner = source.owner.clone();
            filter
                .button(lists.rows(filter).len(), cx)
                .on_click(move |_, window, cx| {
                    if let Some(owner) = owner.upgrade() {
                        owner.update(cx, |workspace, cx| {
                            if let Some(panel) = workspace.focus_panel::<HubPanel>(window, cx) {
                                panel.update(cx, |panel, cx| {
                                    panel.filter = filter;
                                    panel.focus.focus(window, cx);
                                    if writable {
                                        panel.overview = true;
                                        if let Some((_, board)) = &panel.live {
                                            board.update(cx, |board, _| board.overview = true);
                                        }
                                    }
                                    cx.notify();
                                });
                            }
                        });
                    }
                })
        }))
    }
}

#[test]
fn lists_count_tasks_requests_and_latest_non_archived_results() -> anyhow::Result<()> {
    use serde_json::json;
    let tasks = (1..=5)
        .map(|id| {
            json!({
                "task_id":id.to_string(),"title":format!("Task {id}"),"status":"needs_review",
                "revision":"1","archived":id==4,"allowed_actions":[]
            })
        })
        .collect::<Vec<_>>();
    let active = json!({"task_id":"1","run_token":"a","run":null,"role":"implement"});
    let pending = |id| json!({"task_id":"1","run_token":"a","request_id":id,"kind":"question","text":"test","deadline":""});
    let result = |id, run, state| json!({"task_id":id,"run":run,"step":1,"state":state});
    let view: View = serde_json::from_value(json!({
        "project_id":"test","cursor":{"epoch":"test","seq":"1"},"tasks":tasks,"queue":[],
        "active":[active,active],"pending":[pending("a"),pending("b"),pending("a")],
        "results":[result("1",1,"completed"),result("2",2,"failed"),result("2",1,"completed"),
            result("3",2,"completed"),result("3",1,"failed"),result("4",1,"completed"),result("5",1,"future")]
    }))?;
    let lists = Lists::new(&view);
    assert_eq!(lists.running.len(), 1);
    assert_eq!(lists.pending.len(), 2);
    assert_eq!(lists.ready.len(), 1);
    assert_eq!(
        lists.ready.first().map(|row| (row.title, row.run)),
        Some(("Task 3", Some(2)))
    );
    Ok(())
}

#[cfg(all(test, feature = "ferron-tests"))]
#[gpui::test]
async fn separate_windows_and_panel_focus(cx: &mut gpui::TestAppContext) {
    use gpui::UpdateGlobal;
    use project::{FakeFs, Project};
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        project::DisableAiSettings::register(cx);
        crate::init(cx);
    });
    let configure = |enabled: bool, cx: &mut App| {
        SettingsStore::update_global(cx, |store, cx| {
            store
                .set_user_settings(
                    &format!(r#"{{"disable_ai":false,"agent_hub":{{"enabled":{enabled}}}}}"#),
                    cx,
                )
                .expect("test preferences");
        });
    };
    cx.update(|cx| configure(true, cx));
    let mut owners = Vec::new();
    let mut sources = Vec::new();
    for _ in 0..2 {
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi, window_context) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let owner = multi.read_with(window_context, |workspace, _| workspace.workspace().clone());
        let hub = window_context.update(|window, cx| {
            owner.update(cx, |workspace, cx| {
                register(workspace, window, cx);
                cx.notify();
                workspace.panel::<HubPanel>(cx).expect("registered panel")
            })
        });
        window_context.run_until_parked();
        window_context.update(|window, cx| {
            owner
                .read(cx)
                .active_pane()
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx)
        });
        window_context.run_until_parked();
        window_context.dispatch_action(TogglePanel);
        window_context.run_until_parked();
        window_context.update(|window, cx| {
            let hub = hub.read(cx);
            assert_eq!(hub.position(window, cx), DockPosition::Right);
            assert!(hub.focus.contains_focused(window, cx));
            assert!(hub.source.read(cx).current(cx).is_err());
            sources.push(hub.source.entity_id());
        });
        window_context.update(|window, cx| {
            owner
                .read(cx)
                .dock_at_position(DockPosition::Right)
                .clone()
                .update(cx, |dock, cx| {
                    dock.resize_panel_sizes(Some(px(480.)), None, window, cx)
                });
        });
        window_context.run_until_parked();
        window_context.update(|window, cx| {
            assert_eq!(
                hub.read(cx).initial_size_state(window, cx).size,
                Some(px(480.))
            )
        });
        window_context.dispatch_action(menu::Cancel);
        window_context.run_until_parked();
        window_context
            .update(|window, cx| assert!(!hub.read(cx).focus.contains_focused(window, cx)));
        owners.push(owner);
    }
    assert_ne!(sources.first(), sources.last());
    cx.update(|cx| configure(false, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        for owner in &owners {
            assert!(owner.read(cx).panel::<HubPanel>(cx).is_none());
        }
    });
    cx.update(|cx| configure(true, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        for owner in owners {
            assert!(owner.read(cx).panel::<HubPanel>(cx).is_some());
        }
    });
}
