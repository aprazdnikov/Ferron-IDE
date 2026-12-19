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
                checked: None,
                notice: None,
                task: None,
                cancelled: Arc::default(),
            }
        })
        .into_any_element()
}

#[derive(PartialEq)]
struct Scope {
    roots: Vec<PathBuf>,
    binary: Option<PathBuf>,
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
        binary: panel.settings.binary.as_ref().map(PathBuf::from),
        profile: panel.profile.clone(),
    })
}

struct Diagnostics {
    panel: Entity<Subscription>,
    _observer: gpui::Subscription,
    scope: Option<Scope>,
    checked: Option<(Installation, Capabilities)>,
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
    fn reset(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.task = None;
        self.checked = None;
        self.notice = None;
    }

    fn check(&mut self, desktop: bool, cx: &mut Context<Self>) {
        let panel = self.panel.read(cx);
        let Some(current) = scope(panel, cx) else {
            return;
        };
        if self.task.is_some() || self.scope.as_ref() != Some(&current) {
            return;
        }
        let open = if desktop {
            let Some((selection, access)) = panel.permission(cx) else {
                return;
            };
            let Some((program, _)) = &self.checked else {
                return;
            };
            if panel
                .session
                .as_ref()
                .is_some_and(|session| !session.profile_valid())
            {
                return;
            }
            let Ok(endpoint) =
                Endpoint::isolated(&selection.profile, Path::new(&selection.profile))
            else {
                self.notice = Some((
                    "Check the profile directory, permissions and Hub service.",
                    Color::Warning,
                ));
                cx.notify();
                return;
            };
            Some((selection, access, program.clone(), endpoint))
        } else {
            self.checked = None;
            None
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
            let program = discover(current.binary.as_deref(), &current.roots)
                .map_err(|_| "Agent Hub not found")?;
            let capabilities = program
                .probe(&token)
                .map_err(|_| "Could not verify the Hub executable.")?;
            Ok(Some((program, capabilities)))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                this.task = None;
                if this.scope != scope(this.panel.read(cx), cx) {
                    this.reset();
                } else {
                    match result {
                        Ok(Some(checked)) => this.checked = Some(checked),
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
        let mut actions = h_flex().gap_2().flex_wrap().child(
            Button::new(
                "probe-hub",
                label(if self.task.is_some() {
                    "Checking…"
                } else {
                    "Check installed Hub"
                }),
            )
            .style(ui::ButtonStyle::Tinted(ui::TintColor::Accent))
            .disabled(!allowed || self.task.is_some())
            .on_click(cx.listener(|this, _, _, cx| this.check(false, cx))),
        );
        if let Some((program, caps)) = self.checked.as_ref().filter(|_| allowed) {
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
            if caps.desktop_open {
                actions = actions.child(
                    Button::new("open-hub-settings", label("Open Hub settings in Desktop"))
                        .disabled(!permit || self.task.is_some() || phase == Phase::ProfileChanged)
                        .on_click(cx.listener(|this, _, _, cx| this.check(true, cx))),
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
