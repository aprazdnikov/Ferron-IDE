use super::*;
use std::{cell::Cell, rc::Rc};

// A concurrent fork can inherit another test's writable script descriptor until exec,
// making a freshly written fixture fail with ETXTBSY.
#[cfg(unix)]
pub(crate) fn executable_fixture() -> anyhow::Result<std::sync::MutexGuard<'static, ()>> {
    static FIXTURES: std::sync::Mutex<()> = std::sync::Mutex::new(());
    FIXTURES
        .lock()
        .map_err(|_| anyhow::anyhow!("Process fixture failed"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Event {
    AccessRequested,
    Result(u32),
}

struct Subscription(Rc<Cell<usize>>);

impl Drop for Subscription {
    fn drop(&mut self) {
        self.0.update(|count| count - 1);
    }
}

#[derive(Default)]
struct Fake {
    calls: Cell<usize>,
    probes: Cell<usize>,
    subscriptions: Rc<Cell<usize>>,
    pending: Cell<Option<Binding>>,
    failure: Cell<Option<Failure>>,
}

impl Fake {
    fn call(&self) -> Result<(), Failure> {
        self.calls.update(|count| count + 1);
        self.failure.take().map_or(Ok(()), Err)
    }
}

impl HubConnection for Fake {
    type Request = ();
    type Reply = Event;
    type Subscription = Subscription;

    fn probe(&self, _: &Selection) -> Result<(), Failure> {
        self.probes.update(|count| count + 1);
        self.call()
    }

    fn hello(&self, _: &Selection, _: u64) -> Result<(), Failure> {
        self.call()
    }

    fn authorize(&self, _: &Selection, _: u64) -> Result<(), Failure> {
        self.call()
    }

    fn resolve(&self, _: &Selection, _: u64) -> Result<String, Failure> {
        self.call()?;
        Ok("project".into())
    }

    fn subscribe(&self, _: &Binding) -> Result<Subscription, Failure> {
        self.call()?;
        self.subscriptions.update(|count| count + 1);
        Ok(Subscription(self.subscriptions.clone()))
    }

    fn request(&self, binding: &Binding, _: ()) -> Result<(), Failure> {
        self.call()?;
        self.pending.set(Some(binding.clone()));
        Ok(())
    }

    fn disconnect(&self, _: u64) {
        self.calls.update(|count| count + 1);
    }
}

fn selection() -> Selection {
    Selection {
        profile: "test".into(),
        machine: "local".into(),
        canonical_root: "/a/demo".into(),
    }
}
#[test]
fn disabled_never_spawns() {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    assert_eq!(window.connect(Access::default), Err(Failure::Denied));
    assert_eq!(hub.calls.get(), 0);
    assert_eq!(hub.probes.get(), 0);
}
#[test]
fn late_reply_ignored() -> Result<(), Failure> {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    window.connect(enabled)?;
    window.request(enabled, ())?;
    window.connect(enabled)?;
    let ticket = hub.pending.take().ok_or(Failure::NotReady)?;
    assert!(!window.receive(enabled, &ticket, Event::Result(42)));
    assert_eq!(window.content(enabled), None);
    Ok(())
}

#[test]
fn trust_revoked_while_pending() -> Result<(), Failure> {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    window.connect(enabled)?;
    let ticket = window.request(enabled, ())?;
    assert!(window.receive(enabled, &ticket, Event::Result(1)));
    let restricted = || Access {
        trusted: false,
        ..enabled()
    };
    assert_eq!(window.refresh(restricted), Err(Failure::Denied));
    assert_eq!(hub.subscriptions.get(), 0);
    assert_eq!(window.content(enabled), None);
    assert!(!window.receive(enabled, &ticket, Event::Result(2)));
    assert_eq!(window.reconnect(enabled), Err(Failure::NotReady));
    assert_eq!(window.request(enabled, ()), Err(Failure::NotReady));
    Ok(())
}

fn enabled() -> Access {
    Access {
        user_enabled: true,
        trusted: true,
        local: true,
        consent: Some(policy::Consent {
            selection: selection(),
            channel: Channel::Hub,
        }),
        ..Access::default()
    }
}

#[test]
fn forbidden_project_never_probes() {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    let restrictions: [fn() -> Access; 6] = [
        || Access {
            project_disabled: true,
            ..enabled()
        },
        || Access {
            file_disabled: true,
            ..enabled()
        },
        || Access {
            user_enabled: false,
            ..enabled()
        },
        || Access {
            trusted: false,
            ..enabled()
        },
        || Access {
            local: false,
            ..enabled()
        },
        || Access {
            consent: None,
            ..enabled()
        },
    ];
    for denied in restrictions {
        assert_eq!(window.connect(denied), Err(Failure::Denied));
        assert_eq!(window.reconnect(denied), Err(Failure::Denied));
        assert_eq!(window.request(denied, ()), Err(Failure::Denied));
        assert_eq!(window.probe(denied), Err(Failure::Denied));
    }
    assert_eq!(hub.calls.get(), 0);
    assert_eq!(hub.probes.get(), 0);
}

#[test]
fn simulated_stream() -> Result<(), Failure> {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    window.connect(enabled)?;
    window.request(enabled, ())?;
    let ticket = hub.pending.take().ok_or(Failure::NotReady)?;
    for event in [Event::AccessRequested, Event::Result(1), Event::Result(2)] {
        assert!(window.receive(enabled, &ticket, event));
        assert_eq!(window.content(enabled), Some(&event));
    }
    for (failure, state) in [
        (Failure::Disconnected, State::Stale),
        (Failure::IncompleteFrame, State::Failed),
    ] {
        hub.failure.set(Some(failure));
        assert_eq!(window.request(enabled, ()), Err(failure));
        assert_eq!(window.state(), state);
        assert_eq!(window.request(enabled, ()), Err(Failure::NotReady));
        window.reconnect(enabled)?;
    }
    Ok(())
}

#[test]
fn permissions_are_scoped() {
    for channel in [Channel::Mcp, Channel::Acp] {
        assert!(!enabled().permits(&selection(), channel));
        let mut access = enabled();
        access.consent = Some(policy::Consent {
            selection: selection(),
            channel,
        });
        assert!(access.permits(&selection(), channel));
        access.trusted = false;
        assert!(!access.permits(&selection(), channel));
    }
    let other = Selection {
        canonical_root: "/other/work".into(),
        ..selection()
    };
    assert!(!enabled().permits(&other, Channel::Hub));
}

#[test]
fn windows_are_independent() -> Result<(), Failure> {
    let hub = Rc::new(Fake::default());
    let mut first = WindowSession::new(&hub, selection());
    let mut second = WindowSession::new(&hub, selection());
    first.connect(enabled)?;
    second.connect(enabled)?;
    let ticket = first.request(enabled, ())?;
    assert!(!second.receive(enabled, &ticket, Event::AccessRequested));
    drop(first);
    assert_eq!(hub.subscriptions.get(), 1);
    second.request(enabled, ())?;
    Ok(())
}

#[test]
fn policy_changes_during_connect() {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    let mut access = Some(enabled());
    assert_eq!(
        window.connect(|| access.take().unwrap_or_default()),
        Err(Failure::Denied)
    );
    assert_eq!(hub.calls.get(), 2);
    assert_eq!(hub.subscriptions.get(), 0);
}

#[test]
fn revoked_session_cannot_probe_after_trust_returns() -> Result<(), Failure> {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    window.connect(enabled)?;
    assert_eq!(window.refresh(Access::default), Err(Failure::Denied));
    hub.failure.set(Some(Failure::Disconnected));
    assert_eq!(window.probe(enabled), Err(Failure::NotReady));
    assert_eq!(hub.probes.get(), 0);
    assert_eq!(window.reconnect(enabled), Err(Failure::NotReady));
    Ok(())
}

#[test]
fn stale_event_cannot_revoke_new_binding() -> Result<(), Failure> {
    let hub = Rc::new(Fake::default());
    let mut window = WindowSession::new(&hub, selection());
    window.connect(enabled)?;
    let ticket = window.request(enabled, ())?;
    window.connect(enabled)?;
    assert!(!window.receive(Access::default, &ticket, Event::Result(1)));
    assert_eq!(window.state(), State::Ready);
    Ok(())
}

#[test]
fn hub_not_installed() {
    let hub = Rc::new(Fake::default());
    hub.failure.set(Some(Failure::NotInstalled));
    let mut window = WindowSession::new(&hub, selection());
    assert_eq!(window.connect(enabled), Err(Failure::NotInstalled));
    assert_eq!(window.state(), State::NotInstalled);
    assert_eq!(window.request(enabled, ()), Err(Failure::NotReady));
    assert_eq!(hub.subscriptions.get(), 0);
}

#[cfg(test)]
#[path = "contract_tests.rs"]
mod contract;

#[test]
fn remote_conflicts_invalidate_until_resync() -> Result<(), Failure> {
    use protocol::ErrorKind::*;
    for kind in [
        AccessDenied,
        WrongProject,
        Expired,
        StaleRevision,
        StaleRules,
        StaleRun,
        StaleResult,
        OutcomeUnknown,
    ] {
        let hub = Rc::new(Fake::default());
        let mut window = WindowSession::new(&hub, selection());
        window.connect(enabled)?;
        let ticket = window.request(enabled, ())?;
        assert!(window.receive(enabled, &ticket, Event::Result(1)));
        window.draft = "pending text".into();
        hub.failure.set(Some(Failure::Protocol(kind)));
        assert_eq!(window.request(enabled, ()), Err(Failure::Protocol(kind)));
        assert_eq!(window.content(enabled), None, "{kind:?}");
        assert_eq!(window.draft, "pending text");
        if matches!(kind, AccessDenied | WrongProject | Expired) {
            assert_eq!(window.state(), State::Disabled);
            assert_eq!(window.reconnect(enabled), Err(Failure::NotReady));
        } else {
            assert_eq!(window.state(), State::Stale);
        }
        assert_eq!(hub.subscriptions.get(), 0);
        let calls = hub.calls.get();
        assert_eq!(window.request(enabled, ()), Err(Failure::NotReady));
        assert_eq!(hub.calls.get(), calls);
        assert!(!window.receive(enabled, &ticket, Event::Result(2)));
        window.connect(enabled)?;
        window.request(enabled, ())?;
    }
    Ok(())
}

#[cfg(feature = "ferron-tests")]
#[gpui::test]
async fn real_policy_revocation(cx: &mut gpui::TestAppContext) {
    use gpui::UpdateGlobal as _;
    use project::{
        DisableAiSettings, FakeFs, Project, ProjectPath,
        trusted_worktrees::{self, PathTrust, TrustedWorktrees},
    };
    use settings::{LocalSettingsKind, LocalSettingsPath, Settings, SettingsStore};
    use util::rel_path::RelPath;

    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        DisableAiSettings::register(cx);
        SettingsStore::update_global(cx, |store, cx| {
            store
                .set_user_settings(r#"{"disable_ai":false}"#, cx)
                .expect("valid opt-in");
        });
        trusted_worktrees::init(Default::default(), cx);
    });
    let root = selection().canonical_root;
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(&root, serde_json::json!({"sample.txt":""}))
        .await;
    let project = Project::test_with_worktree_trust(fs, [root.as_path()], cx).await;
    cx.run_until_parked();
    let (store, worktree_id) = project.read_with(cx, |project, cx| {
        (
            project.worktree_store(),
            project
                .worktrees(cx)
                .next()
                .expect("test worktree")
                .read(cx)
                .id(),
        )
    });
    let path = ProjectPath {
        worktree_id,
        path: RelPath::empty_arc(),
    };
    let trusted = cx.update(|cx| TrustedWorktrees::try_get_global(cx).expect("trust store"));
    let paths = || [PathTrust::Worktree(worktree_id)].into_iter().collect();
    let access = |cx: &gpui::App| {
        Access::for_project(
            project.read(cx),
            &path,
            Some(policy::Consent {
                selection: selection(),
                channel: Channel::Hub,
            }),
            cx,
        )
    };
    let hub = Rc::new(Fake::default());
    let window = cx.update(|cx| {
        WindowSession::for_project(&hub, selection(), &project, path.clone(), cx)
            .expect("observed window")
    });
    let connect = |cx: &mut gpui::TestAppContext| {
        window.update(cx, |window, cx| window.connect(|| access(cx)))
    };
    assert_eq!(connect(cx), Err(Failure::Denied));
    assert_eq!(hub.calls.get(), 0);
    trusted.update(cx, |trusted, cx| trusted.trust(&store, paths(), cx));
    connect(cx).expect("trusted project");
    window.update(cx, |window, cx| {
        let ticket = window.request(|| access(cx), ()).expect("authorized");
        assert!(window.receive(|| access(cx), &ticket, Event::Result(1)));
    });
    assert_eq!(hub.subscriptions.get(), 1);
    trusted.update(cx, |trusted, cx| {
        trusted.restrict(store.downgrade(), paths(), cx);
        trusted.trust(&store, paths(), cx);
    });
    assert_eq!(hub.subscriptions.get(), 0);
    window.update(cx, |window, cx| {
        assert_eq!(window.content(|| access(cx)), None);
        assert_eq!(window.request(|| access(cx), ()), Err(Failure::NotReady));
        assert_eq!(window.reconnect(|| access(cx)), Err(Failure::NotReady));
    });
    connect(cx).expect("explicit reconnect");
    let local = |cx: &mut gpui::TestAppContext, content| {
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store
                    .set_local_settings(
                        worktree_id,
                        LocalSettingsPath::InWorktree(RelPath::empty_arc()),
                        LocalSettingsKind::Settings,
                        content,
                        cx,
                    )
                    .expect("project restriction");
            });
        })
    };
    local(cx, Some(r#"{"disable_ai":true}"#));
    assert_eq!(hub.subscriptions.get(), 0);
    let calls = hub.calls.get();
    assert_eq!(connect(cx), Err(Failure::Denied));
    assert_eq!(hub.calls.get(), calls);
    local(cx, None);
    window.update(cx, |window, cx| {
        assert_eq!(window.reconnect(|| access(cx)), Err(Failure::NotReady))
    });
    connect(cx).expect("explicit reconnect after project restriction");
}
