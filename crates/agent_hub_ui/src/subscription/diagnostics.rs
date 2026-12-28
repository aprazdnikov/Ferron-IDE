use super::*;
use agent_hub::{
    client::agent_hub::AgentInfo,
    discovery::{Capabilities, Installation},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub fn settings_panel(
    owner: Entity<workspace::Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    window
        .use_keyed_state(("hub-diagnostics", owner.entity_id()), cx, |_, cx| {
            let panel = owner.update(cx, |workspace, cx| panel(cx.entity(), workspace, cx));
            Diagnostics::new(panel, cx)
        })
        .into_any_element()
}

#[derive(PartialEq)]
struct Scope {
    roots: Vec<PathBuf>,
    settings: AgentHubSettingsContent,
    trust_revision: u64,
    profile: Option<PathBuf>,
}

fn scope(panel: &Subscription, cx: &App) -> Option<Scope> {
    if panel.owner.upgrade().is_none()
        || panel.settings.enabled != Some(true)
        || panel.settings != config(cx)
    {
        return None;
    }
    let project = panel.project.read(cx);
    let roots = panel.roots(cx);
    if roots.is_empty()
        || !project.visible_worktrees(cx).all(|tree| {
            Access::project_permitted(
                project,
                &ProjectPath {
                    worktree_id: tree.read(cx).id(),
                    path: RelPath::empty_arc(),
                },
                cx,
            )
        })
        || panel
            .source
            .as_ref()
            .is_some_and(|source| !Access::project_permitted(project, source, cx))
    {
        return None;
    }
    Some(Scope {
        roots,
        settings: panel.settings.clone(),
        trust_revision: panel.trust_revision,
        profile: panel.profile.clone(),
    })
}

enum Inspection {
    Found(Installation),
    Checked(Installation, Capabilities),
}

enum Operation {
    Find,
    Confirm,
    Desktop,
}

struct Diagnostics {
    panel: Entity<Subscription>,
    _observer: gpui::Subscription,
    scope: Option<Scope>,
    inspection: Option<Inspection>,
    notice: Option<(&'static str, Color)>,
    task: Option<Task<()>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Diagnostics {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Diagnostics {
    fn new(panel: Entity<Subscription>, cx: &mut Context<Self>) -> Self {
        let observer = cx.observe(&panel, |this: &mut Diagnostics, panel, cx| {
            let panel = panel.read(cx);
            let current = scope(panel, cx);
            if this.scope != current {
                this.reset();
                this.scope = current;
            }
            cx.notify();
        });
        Diagnostics {
            scope: scope(panel.read(cx), cx),
            panel,
            _observer: observer,
            inspection: None,
            notice: None,
            task: None,
            cancelled: Arc::default(),
        }
    }

    fn reset(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.task = None;
        self.inspection = None;
        self.notice = None;
    }

    fn check(&mut self, operation: Operation, cx: &mut Context<Self>) {
        let panel = self.panel.read(cx);
        let Some(current) = scope(panel, cx) else {
            return;
        };
        if self.task.is_some() || self.scope.as_ref() != Some(&current) {
            return;
        }
        let open = if matches!(operation, Operation::Desktop) {
            let Some((selection, access)) = panel.permission(cx) else {
                return;
            };
            let Some(Inspection::Checked(program, caps)) = &self.inspection else {
                return;
            };
            if !caps.desktop_open
                || panel
                    .session
                    .as_ref()
                    .is_some_and(|session| !session.profile_valid())
            {
                return;
            }
            let Ok(endpoint) = panel.initial_endpoint(&selection, cx) else {
                self.notice = Some((
                    "Check the profile directory, permissions and Hub service.",
                    Color::Warning,
                ));
                cx.notify();
                return;
            };
            Some((selection, access, program.clone(), endpoint))
        } else {
            None
        };
        let approved = match operation {
            Operation::Confirm => {
                let Some(Inspection::Found(program)) = self.inspection.take() else {
                    return;
                };
                Some(program)
            }
            Operation::Find => {
                self.inspection = None;
                None
            }
            Operation::Desktop => None,
        };
        self.notice = None;
        self.cancelled = Arc::default();
        let token = self.cancelled.clone();
        let work = cx.background_spawn(async move {
            if let Some((selection, access, program, endpoint)) = open {
                return endpoint
                    .open_desktop(&access, &selection, &program, &token)
                    .map(|_| None)
                    .map_err(|_| "Could not open Hub Desktop for this profile.");
            }
            let program = discover(
                current.settings.binary.as_deref().map(Path::new),
                &current.roots,
            )
            .map_err(|_| "Agent Hub not found")?;
            if !program
                .path()
                .to_str()
                .is_some_and(|path| !path.contains(char::is_control))
            {
                return Err("Could not verify the Hub executable.");
            }
            let Some(approved) = approved else {
                return Ok(Some(Inspection::Found(program)));
            };
            if approved != program {
                return Err("Agent Hub changed");
            }
            let capabilities = program
                .probe(&token)
                .map_err(|_| "Could not verify the Hub executable.")?;
            Ok(Some(Inspection::Checked(program, capabilities)))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                this.task = None;
                if this.scope != scope(this.panel.read(cx), cx) {
                    this.reset();
                } else {
                    match result {
                        Ok(Some(inspection)) => this.inspection = Some(inspection),
                        Ok(None) => this.notice = Some(("Desktop opened", Color::Success)),
                        Err(message) => this.notice = Some((message, Color::Warning)),
                    }
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }
}

fn authorization(value: Option<&str>) -> &'static str {
    match value {
        Some("authorized") => "Signed in",
        Some("unauthorized") => "Not signed in",
        Some("not_required") => "Sign-in not required",
        _ => "Not checked",
    }
}

fn agent_row(agent: &AgentInfo, cx: &App) -> impl IntoElement {
    let label = |text| UiLanguage::label(cx, text);
    let (state, color) = match agent.state.as_str() {
        "available" => ("CLI available", Color::Success),
        "unavailable" => ("CLI unavailable", Color::Warning),
        _ => ("Unknown CLI state", Color::Muted),
    };
    let value = |value: Option<&str>| {
        value
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| label("Not reported").to_string())
    };
    let limits = agent.limits.as_ref().map(|limits| {
        format!(
            "{} · {}     {} · {}",
            label("Parallel runs"),
            limits.parallel,
            label("Prompt bytes"),
            limits.prompt_bytes
        )
    });
    let mut row = v_flex()
        .gap_1()
        .py_2()
        .border_t_1()
        .border_color(cx.theme().colors().border_variant)
        .child(
            h_flex()
                .gap_3()
                .flex_wrap()
                .child(Label::new(agent.backend.clone()).color(Color::Accent))
                .child(Label::new(label(state)).color(color))
                .child(
                    Label::new(format!(
                        "{} · {}",
                        label("Authorization"),
                        label(authorization(agent.authorization.as_deref()))
                    ))
                    .color(Color::Muted),
                ),
        )
        .child(
            Label::new(format!(
                "{} · {}     {} · {}     {} · {}",
                label("Mode"),
                value(agent.mode.as_deref()),
                label("Model"),
                value(agent.model.as_deref()),
                label("Limits"),
                value(limits.as_deref())
            ))
            .size(LabelSize::Small)
            .color(Color::Muted),
        );
    if agent.state == "unavailable" || agent.reason.is_some() {
        let reason = match agent.reason.as_deref() {
            Some("isolated_profile") => {
                label("External execution is disabled in this isolated profile.").to_string()
            }
            Some("cli_unavailable") => label("CLI unavailable").to_string(),
            reason => value(reason),
        };
        row = row.child(
            Label::new(format!("{} · {}", label("Reason"), reason))
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
    }
    row
}

impl Render for Diagnostics {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.panel.read(cx);
        let label = |text| UiLanguage::label(cx, text);
        let allowed = self.scope.is_some() && self.scope == scope(panel, cx);
        let permit = allowed && panel.permission(cx).is_some();
        let state = panel
            .session
            .as_ref()
            .filter(|_| permit)
            .map(Session::state);
        let phase = if panel.failed {
            Phase::Failed
        } else {
            state
                .as_ref()
                .map_or(Phase::Disconnected, |state| state.phase)
        };
        let welcome = state.as_ref().and_then(|state| state.welcome.as_ref());
        let mut body = v_flex()
            .gap_2()
            .w_full()
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(Label::new(label("Hub service")).size(LabelSize::Large))
                    .child(Label::new(label(phase_label(phase))).color(match phase {
                        Phase::Ready => Color::Success,
                        Phase::Failed
                        | Phase::Incompatible
                        | Phase::TimedOut
                        | Phase::ProfileChanged
                        | Phase::RevokeFailed => Color::Warning,
                        _ => Color::Muted,
                    })),
            )
            .child(
                Label::new(
                    welcome
                        .map(|hello| format!("v{}  ·  IPC {}", hello.app_version, hello.version))
                        .unwrap_or_else(|| label("Service version not reported").to_string()),
                )
                .color(Color::Muted),
            );
        if !cfg!(target_os = "linux") {
            body = body.child(Label::new(label(
                "Local tasks only. SSH, ACP, teams and GitLab are unavailable on this platform.",
            )));
            if let Some(hello) = welcome {
                let capabilities = ["tasks.read", "tasks.write", "interactions", "agents.select"]
                    .into_iter()
                    .filter(|name| hello.capabilities.iter().any(|value| value == name))
                    .collect::<Vec<_>>();
                body = body.child(Label::new(capabilities.join(" · ")));
            }
        }
        if phase == Phase::Incompatible
            || matches!(&self.inspection,Some(Inspection::Checked(_, caps)) if allowed && !caps.service)
        {
            body=body.child(Label::new(label("IPC 1.x is required. You can check the executable, update Agent Hub or select another program, then reconnect.")).color(Color::Warning));
        }
        let inspection = self.inspection.as_ref().filter(|_| allowed);
        let pending = matches!(inspection, Some(Inspection::Found(_)));
        let title = if self.task.is_some() {
            "Checking…"
        } else if pending {
            "Trust and check"
        } else {
            "Find Agent Hub"
        };
        let mut actions = h_flex().gap_2().flex_wrap().child(
            Button::new("probe-hub", label(title))
                .tab_index(0isize)
                .style(ui::ButtonStyle::Tinted(ui::TintColor::Accent))
                .disabled(!allowed || self.task.is_some())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.check(
                        if pending {
                            Operation::Confirm
                        } else {
                            Operation::Find
                        },
                        cx,
                    );
                })),
        );
        if let Some(Inspection::Found(program)) = inspection {
            body = body
                .child(Label::new(label("Agent Hub executable")).color(Color::Muted))
                .child(Label::new(program.path().display().to_string()));
            actions = actions.child(
                Button::new("cancel-hub", label("Cancel"))
                    .tab_index(0isize)
                    .on_click(cx.listener(|this, event, window, cx| {
                        if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                            window.focus_prev(cx);
                        }
                        this.reset();
                        cx.notify();
                    })),
            );
        }
        if let Some(Inspection::Checked(program, caps)) = inspection {
            body = body.child(Label::new(format!(
                "{}  ·  {}  ·  {}",
                label("Agent Hub executable"),
                program.path().display(),
                if caps.version.is_empty() {
                    label("Not reported").to_string()
                } else {
                    format!("v{}", caps.version)
                }
            )));
            if !caps.service {
                body = body.child(
                    Label::new(label("This executable does not advertise IPC 1.0."))
                        .color(Color::Warning),
                );
            }
            if caps.desktop_open && (cfg!(target_os = "linux") || phase != Phase::DesktopRequired) {
                actions = actions.child(
                    Button::new("open-hub-settings", label("Open Hub settings in Desktop"))
                        .tab_index(0isize)
                        .disabled(!permit || self.task.is_some() || phase == Phase::ProfileChanged)
                        .on_click(cx.listener(|this, _, _, cx| this.check(Operation::Desktop, cx))),
                );
            }
        }
        body = body.child(actions);
        if let Some((notice, color)) = self.notice {
            body = body.child(Label::new(label(notice)).color(color));
        }
        if panel.revoke_unconfirmed {
            body = body.child(
                Label::new(label(
                    "Binding removed locally. Verify revocation in Agent Hub.",
                ))
                .color(Color::Warning),
            );
        }
        body = body.child(Label::new(label("CLI executors")).size(LabelSize::Large));
        if let Some(snapshot) = state.as_ref().and_then(|state| state.snapshot.as_ref()) {
            body =
                body.child(Label::new(snapshot.project.canonical_root.clone()).color(Color::Muted));
        }
        match state.as_ref().and_then(|state| state.agents.as_deref()) {
            Some([]) => body.child(Label::new(label("Hub returned an empty CLI list."))),
            Some(agents) => body.children(agents.iter().map(|agent| agent_row(agent, cx))),
            None => body.child(
                Label::new(label(if phase == Phase::Ready {
                    "CLI details not reported"
                } else {
                    "Connect a project to see its CLI executors."
                }))
                .color(Color::Muted),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authorization_requires_explicit_evidence() {
        for value in [None, Some("unknown"), Some("available"), Some("future")] {
            assert_eq!(authorization(value), "Not checked");
        }
        assert_eq!(authorization(Some("authorized")), "Signed in");
        assert_eq!(authorization(Some("unauthorized")), "Not signed in");
        assert_eq!(authorization(Some("not_required")), "Sign-in not required");
    }
}

#[cfg(all(test, feature = "ferron-tests", target_os = "linux"))]
#[gpui::test]
async fn approval_is_scoped_to_the_file_settings_and_trust(cx: &mut gpui::TestAppContext) {
    use gpui::UpdateGlobal as _;
    use project::{
        DisableAiSettings, FakeFs, Fs,
        trusted_worktrees::{self, PathTrust},
    };
    use settings::Settings as _;
    use std::{fs, os::unix::fs::PermissionsExt};
    let home = tempfile::tempdir().expect("private home");
    let root = home.path().join("project");
    fs::create_dir(&root).expect("project");
    let program = home.path().join("agent-hub");
    let log = home.path().join("calls");
    let install = || {
        let replacement = home.path().join("replacement");
        fs::write(
            &replacement,
            r#"#!/bin/sh
echo "$1" >> calls
case "$1" in
--help) echo 'agent-hub --version --capabilities-json';;
--version) echo 'agent-hub 1.0';;
--capabilities-json) echo '{"app_version":"1.0","features":[],"ipc_versions":["1.0"]}';;
esac
"#,
        )
        .expect("probe");
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o700)).expect("executable");
        fs::rename(replacement, &program).expect("install");
    };
    install();
    let configure = |notify: bool, cx: &mut App| {
        SettingsStore::update_global(cx, |store, cx| {
            store.set_user_settings(&format!(r#"{{"disable_ai":false,"agent_hub":{{"enabled":true,"binary":"{}","notifications":{notify}}}}}"#,program.display()),cx).expect("settings");
        });
    };
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DisableAiSettings::register(cx);
        configure(false, cx);
        trusted_worktrees::init(Default::default(), cx);
    });
    let fake = FakeFs::new(cx.executor());
    fake.create_dir(&root).await.expect("fake root");
    let project = Project::test_with_worktree_trust(fake, [root.as_path()], cx).await;
    cx.run_until_parked();
    let (store, id) = project.read_with(cx, |project, cx| {
        (
            project.worktree_store(),
            project.worktrees(cx).next().expect("root").read(cx).id(),
        )
    });
    let trust = cx.update(|cx| TrustedWorktrees::try_get_global(cx).expect("trust store"));
    let paths = || [PathTrust::Worktree(id)].into_iter().collect();
    trust.update(cx, |trust, cx| trust.trust(&store, paths(), cx));
    let (owner, cx) =
        cx.add_window_view(|window, cx| workspace::Workspace::test_new(project, window, cx));
    let connection = owner.update(cx, |workspace, cx| panel(cx.entity(), workspace, cx));
    let diagnostics = cx.new(|cx| Diagnostics::new(connection, cx));
    let check = |operation, cx: &mut gpui::VisualTestContext| {
        diagnostics.update(cx, |this, cx| this.check(operation, cx));
        cx.run_until_parked();
    };
    let find = |cx: &mut gpui::VisualTestContext| {
        check(Operation::Find, cx);
        assert!(diagnostics.read_with(cx,|view,_| matches!(&view.inspection,Some(Inspection::Found(found)) if found.path()==program)));
        assert!(!log.exists());
    };
    let rejected = |reason: &str, cx: &mut gpui::VisualTestContext| {
        check(Operation::Confirm, cx);
        assert!(!log.exists(), "{reason}");
        assert!(
            diagnostics.read_with(cx, |view, _| view.inspection.is_none()),
            "{reason}"
        );
        println!("{reason}: 0 calls");
    };
    find(cx);
    diagnostics.update(cx, |view, _| view.reset());
    rejected("cancelled", cx);
    find(cx);
    install();
    rejected("replaced", cx);
    find(cx);
    fs::set_permissions(&program, fs::Permissions::from_mode(0o600)).expect("deny execution");
    rejected("permissions changed", cx);
    install();
    find(cx);
    fs::remove_dir(&root).expect("remove empty project");
    std::os::unix::fs::symlink(home.path(), &root).expect("redirect project over the executable");
    rejected("project now contains the program", cx);
    fs::remove_file(&root).expect("remove redirect");
    fs::create_dir(&root).expect("restore project");
    find(cx);
    cx.update(|_, cx| configure(true, cx));
    cx.run_until_parked();
    rejected("settings changed", cx);
    find(cx);
    trust.update(cx, |trust, cx| {
        trust.restrict(store.downgrade(), paths(), cx)
    });
    cx.run_until_parked();
    rejected("trust revoked", cx);
    trust.update(cx, |trust, cx| trust.trust(&store, paths(), cx));
    cx.run_until_parked();
    rejected("trust restored", cx);
    find(cx);
    trust.update(cx, |trust, cx| {
        trust.restrict(store.downgrade(), paths(), cx);
        trust.trust(&store, paths(), cx);
    });
    cx.run_until_parked();
    rejected("trust revoked and restored together", cx);
    find(cx);
    check(Operation::Confirm, cx);
    let calls = fs::read_to_string(log).expect("confirmed calls");
    assert_eq!(calls, "--help\n--version\n--capabilities-json\n");
    println!("confirmed:\n{calls}");
}
