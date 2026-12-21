use super::*;
use agent_hub::client::agent_hub::{
    Snapshot,
    wire::{Card, QueueState, RunState, TaskStatus, View},
};
use agent_settings::AgentSettings;
use audio::{Audio, Sound};
use gpui::{BorrowAppContext, EntityId, SystemNotification};
use settings::{NotifyWhenAgentWaiting, PlaySoundWhenAgentDone, Settings};
use std::collections::{HashMap, HashSet, VecDeque, hash_map::Entry};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum Event {
    Request(String),
    Blocked(String),
    Failed(String, u32),
    Ready(String, u32),
    Accepted,
    Deferred,
}

impl Event {
    fn caption(&self) -> &'static str {
        match self {
            Self::Request(_) => "Pending decisions",
            Self::Blocked(_) => "Task blocked",
            Self::Failed(..) => "Task failed",
            Self::Accepted => "Review accepted",
            Self::Deferred => "Review deferred",
            Self::Ready(..) => "Ready for review",
        }
    }
}

pub(super) fn outcome(view: &View, task: &str) -> Option<(&'static str, Color)> {
    latest(view, task).map(|event| {
        let color = match event {
            Event::Accepted | Event::Deferred => Color::Muted,
            Event::Ready(..) => Color::Success,
            Event::Failed(..) => Color::Error,
            _ => Color::Warning,
        };
        (event.caption(), color)
    })
}

pub(super) fn ready(card: &Card, state: RunState) -> bool {
    !card.archived && card.status == TaskStatus::NeedsReview && state == RunState::Completed
}

fn latest(view: &View, task: &str) -> Option<Event> {
    let card = view
        .tasks
        .iter()
        .find(|card| card.task_id == task && !card.archived)?;
    if view.active.iter().any(|entry| entry.task_id == task) {
        return None;
    }
    if let Some(item) = view.queue.iter().find(|item| item.task_id == task) {
        return (item.state == QueueState::Paused).then(|| Event::Blocked(task.into()));
    }
    let attempt = view
        .results
        .iter()
        .filter(|attempt| attempt.task_id == task)
        .max_by_key(|attempt| attempt.run)?;
    match attempt.state {
        state if ready(card, state) => Some(Event::Ready(task.into(), attempt.run.get())),
        RunState::Completed => match card.status {
            TaskStatus::Accepted => Some(Event::Accepted),
            TaskStatus::Deferred => Some(Event::Deferred),
            _ => None,
        },
        RunState::Failed => Some(Event::Failed(task.into(), attempt.run.get())),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct Scope {
    profile: String,
    root: String,
    repository: String,
}

#[derive(Default)]
struct Alerts {
    foreground: HashSet<EntityId>,
    windows: HashMap<EntityId, (Scope, HashSet<Event>)>,
    history: HashMap<Scope, VecDeque<Event>>,
    visible: HashMap<(Scope, Event), SharedString>,
}
impl gpui::Global for Alerts {}

impl Alerts {
    fn set_visible(&mut self, owner: EntityId, visible: bool) {
        if visible {
            self.foreground.insert(owner);
        } else {
            self.foreground.remove(&owner);
        }
    }

    fn any_visible(&self, scope: &Scope) -> bool {
        self.foreground.iter().any(|owner| {
            self.windows
                .get(owner)
                .is_some_and(|(active, _)| active == scope)
        })
    }

    fn sync(
        &mut self,
        owner: EntityId,
        current: Option<(Scope, HashSet<Event>)>,
        cx: &mut App,
    ) -> Vec<(Event, SharedString)> {
        let previous = self.windows.remove(&owner);
        let mut additions = Vec::new();
        if let Some((scope, events)) = current {
            let initial = previous.as_ref().is_none_or(|(old, _)| old != &scope)
                && !self.windows.values().any(|(other, _)| other == &scope);
            for event in &events {
                let key = (scope.clone(), event.clone());
                if let Entry::Vacant(slot) = self.visible.entry(key) {
                    let tag: SharedString = format!("hub-{}", Uuid::new_v4()).into();
                    slot.insert(tag.clone());
                    if matches!(
                        event,
                        Event::Ready(..) | Event::Failed(..) | Event::Request(_)
                    ) {
                        let history = self.history.entry(scope.clone()).or_default();
                        if history.contains(event) {
                            continue;
                        }
                        if history.len() >= 2048 {
                            history.pop_front();
                        }
                        history.push_back(event.clone());
                    }
                    // Do not announce historical results when opening a project.
                    if !initial || matches!(event, Event::Request(_)) {
                        additions.push((event.clone(), tag))
                    }
                }
            }
            self.windows.insert(owner, (scope, events));
        }
        self.history
            .retain(|scope, _| self.windows.values().any(|(active, _)| scope == active));
        self.visible.retain(|(scope, event), tag| {
            let live = self
                .windows
                .values()
                .any(|(other, events)| other == scope && events.contains(event));
            if !live {
                cx.dismiss_system_notification(tag).detach()
            }
            live
        });
        additions
    }
}

pub(super) fn visibility(owner: EntityId, visible: bool, cx: &mut App) {
    cx.default_global::<Alerts>().set_visible(owner, visible);
}

pub(super) fn remove(id: EntityId, cx: &mut App) {
    cx.update_default_global(|alerts: &mut Alerts, cx| {
        alerts.set_visible(id, false);
        alerts.sync(id, None, cx);
    });
}

fn play_sound(
    enabled: bool,
    new_events: usize,
    setting: PlaySoundWhenAgentDone,
    visible: bool,
) -> bool {
    enabled && new_events > 0 && setting.should_play(visible)
}

pub(super) fn update(
    source: &Entity<Subscription>,
    visible: bool,
    cx: &mut Context<workspace::Workspace>,
) {
    let owner = cx.entity_id();
    let source = source.read(cx);
    let Ok(snapshot) = source.current(cx) else {
        if source.session.as_ref().is_none_or(|session| {
            !matches!(session.state().phase, Phase::Stale | Phase::Connecting)
        }) {
            remove(owner, cx);
        }
        return;
    };
    let Some(session) = source.session.as_ref() else {
        return;
    };
    let Snapshot { view, project, .. } = snapshot.as_ref();
    let scope = Scope {
        profile: session.selection().profile.clone(),
        root: project.canonical_root.clone(),
        repository: project.repository_id.clone(),
    };
    let events = view
        .pending
        .iter()
        .map(|pending| Event::Request(pending.request_id.clone()))
        .chain(
            view.tasks
                .iter()
                .filter(|card| !card.archived)
                .filter_map(|card| latest(view, &card.task_id))
                .filter(|event| !matches!(event, Event::Accepted | Event::Deferred)),
        )
        .collect();
    let (additions, visible) = cx.update_default_global(|alerts: &mut Alerts, cx| {
        alerts.set_visible(owner, visible);
        let additions = alerts.sync(owner, Some((scope.clone(), events)), cx);
        (additions, alerts.any_visible(&scope))
    });
    if additions.is_empty() {
        return;
    }
    let settings = AgentSettings::get_global(cx);
    let enabled = config(cx).notifications == Some(true);
    let sound = play_sound(
        enabled,
        additions.len(),
        settings.play_sound_when_agent_done,
        visible,
    );
    if enabled && settings.notify_when_agent_waiting != NotifyWhenAgentWaiting::Never && !visible {
        deliver(additions, cx);
    }
    if sound {
        Audio::play_sound(Sound::AgentDone, cx)
    }
}
fn deliver(additions: Vec<(Event, SharedString)>, cx: &App) {
    for (event, tag) in additions {
        cx.show_system_notification(SystemNotification {
            tag,
            title: "Agent Hub".into(),
            body: UiLanguage::label(cx, event.caption()).into(),
            actions: Vec::new(),
        });
    }
}

#[cfg(all(test, feature = "ferron-tests"))]
#[gpui::test]
async fn one_notification_two_windows(cx: &mut gpui::TestAppContext) {
    let mut alerts = Alerts::default();
    let scope = Scope {
        profile: "isolated".into(),
        root: "/repo".into(),
        repository: "test".into(),
    };
    let pending = HashSet::from([Event::Request("private-request".into())]);
    let first = cx.new(|_| ());
    let second = cx.new(|_| ());
    cx.update(|cx| {
        cx.set_app_identity("com.example.ferron", "Ferron");
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        for owner in [&first, &second, &first] {
            let notices = alerts.sync(
                owner.entity_id(),
                Some((scope.clone(), pending.clone())),
                cx,
            );
            deliver(notices, cx)
        }
    });
    let shown = cx.shown_system_notifications();
    assert_eq!(shown.len(), 1);
    assert!(
        shown
            .iter()
            .all(|notice| !notice.body.contains("private-request")
                && !notice.tag.contains("private-request"))
    );
    cx.update(|cx| {
        for owner in [&first, &second] {
            assert!(
                alerts
                    .sync(owner.entity_id(), Some((scope.clone(), HashSet::new())), cx)
                    .is_empty()
            )
        }
    });
    cx.run_until_parked();
    assert!(cx.delivered_system_notifications().is_empty());
    cx.update(|cx| {
        let ready = |run| HashSet::from([Event::Ready("one".into(), run)]);
        for (events, count) in [
            (ready(1), 1),
            (HashSet::new(), 0),
            (ready(1), 0),
            (HashSet::new(), 0),
            (ready(1), 0),
            (ready(2), 1),
        ] {
            let notices = [&first, &second]
                .into_iter()
                .map(|owner| {
                    alerts
                        .sync(owner.entity_id(), Some((scope.clone(), events.clone())), cx)
                        .len()
                })
                .sum::<usize>();
            assert_eq!(notices, count);
        }
        let other = Scope {
            root: "/other".into(),
            ..scope.clone()
        };
        alerts.sync(first.entity_id(), Some((other.clone(), HashSet::new())), cx);
        assert_eq!(
            alerts
                .sync(first.entity_id(), Some((other, ready(1))), cx)
                .len(),
            1
        );
        assert!(alerts.history.contains_key(&scope));
        alerts.sync(second.entity_id(), None, cx);
        assert!(!alerts.history.contains_key(&scope));
        alerts.sync(first.entity_id(), None, cx);
        assert!(alerts.history.is_empty());
    });
}

#[test]
fn latest_attempt_and_queue_determine_attention() -> anyhow::Result<()> {
    use serde_json::json;
    let mut view: View = serde_json::from_value(json!({
        "project_id":"A","cursor":{"epoch":"one","seq":"2"},
        "tasks":[{"task_id":"one","title":"Task","revision":"1","status":"needs_review","archived":false,"allowed_actions":[]}], "active":[], "pending":[], "queue":[],
        "results":[{"task_id":"one","run":2,"step":1,"state":"failed"},
                   {"task_id":"one","run":1,"step":1,"state":"completed"}]
    }))?;
    assert_eq!(latest(&view, "one"), Some(Event::Failed("one".into(), 2)));
    view.results.retain(|attempt| attempt.run.get() == 1);
    assert_eq!(latest(&view, "one"), Some(Event::Ready("one".into(), 1)));
    view.tasks
        .first_mut()
        .ok_or_else(|| anyhow::anyhow!("missing card"))?
        .status = TaskStatus::Accepted;
    assert_eq!(latest(&view, "one"), Some(Event::Accepted));
    view.tasks
        .first_mut()
        .ok_or_else(|| anyhow::anyhow!("missing card"))?
        .status = TaskStatus::Deferred;
    assert_eq!(latest(&view, "one"), Some(Event::Deferred));
    view.tasks
        .first_mut()
        .ok_or_else(|| anyhow::anyhow!("missing card"))?
        .archived = true;
    assert_eq!(latest(&view, "one"), None);
    view.tasks
        .first_mut()
        .ok_or_else(|| anyhow::anyhow!("missing card"))?
        .archived = false;
    view.queue.push(serde_json::from_value(
        json!({"task_id":"one","state":"paused","reason":"previous_session"}),
    )?);
    assert_eq!(latest(&view, "one"), Some(Event::Blocked("one".into())));
    view.active.push(serde_json::from_value(
        json!({"task_id":"one","run":null,"run_token":"new","role":"agent"}),
    )?);
    assert_eq!(latest(&view, "one"), None);
    Ok(())
}

#[test]
fn sound_requires_a_new_delivery_and_respects_visibility() {
    use PlaySoundWhenAgentDone::{Always, Never, WhenHidden};
    assert!(!play_sound(false, 1, Always, false));
    assert!(!play_sound(true, 0, Always, false));
    assert!(!play_sound(true, 1, Never, false));
    assert!(!play_sound(true, 1, WhenHidden, true));
    assert!(play_sound(true, 1, WhenHidden, false));
    assert!(play_sound(true, 1, Always, true));
}

#[cfg(all(test, feature = "ferron-tests"))]
#[gpui::test]
async fn additional_window_cannot_consume_an_attempt(cx: &mut gpui::TestAppContext) {
    let scope = Scope {
        profile: "test".into(),
        root: "/repo".into(),
        repository: "repo".into(),
    };
    let first = cx.new(|_| ()).entity_id();
    let second = cx.new(|_| ()).entity_id();
    let ready = |run| HashSet::from([Event::Ready("1".into(), run)]);
    cx.update(|cx| {
        for order in [[first, second], [second, first]] {
            let mut alerts = Alerts::default();
            assert!(
                alerts
                    .sync(first, Some((scope.clone(), HashSet::new())), cx)
                    .is_empty()
            );
            for (events, count) in [
                (ready(1), 1),
                (ready(1), 0),
                (HashSet::new(), 0),
                (ready(1), 0),
                (ready(2), 1),
            ] {
                let delivered = order
                    .into_iter()
                    .map(|owner| {
                        alerts
                            .sync(owner, Some((scope.clone(), events.clone())), cx)
                            .len()
                    })
                    .sum::<usize>();
                assert_eq!(delivered, count);
            }
            for shown in [first, second] {
                for owner in order {
                    alerts.set_visible(owner, owner == shown);
                }
                let mut count = 0;
                for owner in order {
                    let events = ready(if shown == first { 3 } else { 4 });
                    let additions = alerts.sync(owner, Some((scope.clone(), events)), cx);
                    count += additions.len();
                    assert!(alerts.any_visible(&scope));
                    assert!(!play_sound(
                        true,
                        additions.len(),
                        PlaySoundWhenAgentDone::WhenHidden,
                        alerts.any_visible(&scope)
                    ));
                }
                assert_eq!(count, 1);
            }
            for owner in order {
                alerts.sync(owner, None, cx);
            }
            assert!(!alerts.any_visible(&scope));
            assert!(alerts.history.is_empty());
            assert!(
                alerts
                    .sync(second, Some((scope.clone(), ready(4))), cx)
                    .is_empty()
            );
        }
    });
}
