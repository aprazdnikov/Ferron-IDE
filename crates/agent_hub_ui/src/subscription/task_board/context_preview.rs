use super::*;
use crate::context::safe_text;
use agent_hub::client::agent_hub::wire::context::{
    ContextPlan, ContextPreview, Origin, Rules, RulesQuery, Source, Target, text_hash,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ButtonAction {
    Open,
    Back,
    Add,
    Remove(usize),
    Field(usize, bool),
    Confirm,
    Refresh,
}

#[derive(Default)]
pub(super) struct Drafts {
    pub open: bool,
    entries: HashMap<String, Vec<Fragment>>,
    binding: Option<Arc<Snapshot>>,
    rules: Option<Rules>,
    plan: Option<Box<ContextPlan>>,
}

struct Fragment {
    command: Entity<Editor>,
    output: Entity<Editor>,
}

impl Fragment {
    fn new(window: &mut Window, cx: &mut Context<Board>) -> Self {
        let command = field("Command", 1, window, cx);
        let output = field("Redacted output", 3, window, cx);
        for editor in [&command, &output] {
            cx.subscribe(editor, |this, _, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.contexts.plan = None;
                    this.message = None;
                    cx.notify();
                }
            })
            .detach();
        }
        Self { command, output }
    }

    fn source(&self, cx: &App) -> Result<Source, &'static str> {
        let command = self.command.read(cx).text(cx);
        let text = self.output.read(cx).text(cx);
        if !safe_text(&command) || !safe_text(&text) {
            return Err("Check context sources");
        }
        Ok(Source {
            sha256: text_hash(&text),
            text,
            unsaved: false,
            origin: Origin::Command {
                command,
                exit_code: None,
                redacted: true,
                truncated: false,
                build_system: None,
                stack: None,
            },
        })
    }
}

impl Drafts {
    pub fn has(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }
    fn invalidate(&mut self) {
        self.plan = None;
        self.rules = None;
        self.binding = None;
    }
    fn bound(&self, snapshot: &Snapshot) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|bound| std::ptr::eq(bound.as_ref(), snapshot))
    }
    fn sources(&self, id: &str, cx: &App) -> Result<Vec<Source>, &'static str> {
        let fragments = self
            .entries
            .get(id)
            .filter(|items| !items.is_empty())
            .ok_or("Check context sources")?;
        let mut bytes = 0;
        let mut sources = Vec::new();
        for fragment in fragments {
            let source = fragment.source(cx)?;
            bytes += source.line().map_err(reason)?.len() + 1;
            if bytes > 16_384 {
                return Err("Shorten or exclude fragments (16,384 UTF-8 bytes maximum)");
            }
            sources.push(source);
        }
        Ok(sources)
    }
}

impl Board {
    pub(super) fn context_available(&self, snapshot: &Snapshot, card: &Card) -> bool {
        snapshot.context
            && self.action == Action::Start
            && !card.archived
            && allowed(card, "tasks.preview")
            && attempt_count(snapshot, card) == 0
            && !snapshot
                .view
                .active
                .iter()
                .any(|entry| entry.task_id == card.task_id)
    }

    pub(super) fn refresh_context(&mut self, cx: &App) {
        if let Some(binding) = &self.contexts.binding
            && self
                .snapshot(cx)
                .is_none_or(|current| !Arc::ptr_eq(binding, &current))
        {
            self.contexts.invalidate();
        }
    }

    pub(super) fn context_action(
        &mut self,
        action: ButtonAction,
        snapshot: Arc<Snapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        use ButtonAction::*;
        self.root.focus(window, cx);
        self.route.scroll.set_offset(Default::default());
        if action == Back {
            if self.contexts.plan.take().is_none() {
                self.contexts.open = false;
                self.contexts.invalidate();
            }
            return Ok(());
        }
        let card = self
            .card(&snapshot)
            .ok_or("Task changed. Reopen the task")?;
        let id = card.task_id.clone();
        let revision = card.revision;
        let available = self.context_available(&snapshot, card);
        let project_id = snapshot.view.project_id.clone();
        if action == Open {
            self.confirmation = None;
            self.contexts.open = true;
            self.contexts
                .entries
                .entry(id.clone())
                .or_insert_with(|| vec![Fragment::new(window, cx)]);
        }
        if !self.contexts.open {
            return Err("Context changed. Review again");
        }
        if !available {
            return Err("Context unsupported · Draft kept locally");
        }
        let mut sent = None;
        let request = match action {
            Open | Refresh => {
                self.contexts.invalidate();
                Command::Rules(RulesQuery { project_id })
            }
            Add => {
                self.contexts
                    .entries
                    .entry(id)
                    .or_default()
                    .push(Fragment::new(window, cx));
                return Ok(());
            }
            Remove(index) => {
                if let Some(items) = self.contexts.entries.get_mut(&id)
                    && index < items.len()
                {
                    items.remove(index);
                }
                return Ok(());
            }
            Confirm => {
                let rules = self
                    .contexts
                    .rules
                    .as_ref()
                    .filter(|_| self.contexts.bound(&snapshot))
                    .ok_or("Rules changed. Preview again")?;
                let sources = self.contexts.sources(&id, cx)?;
                sent = Some(
                    sources
                        .iter()
                        .map(Source::line)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(reason)?,
                );
                Command::Context(Box::new(ContextPreview {
                    project_id,
                    task_id: id.clone(),
                    expected_revision: revision,
                    rules_revision: rules.rules_revision,
                    action: "start".into(),
                    agent: "fixture".into(),
                    options: TaskOptions {
                        mode: Some("offline".into()),
                        model: Some("scripted".into()),
                        effort: None,
                    },
                    target: Target {
                        repository_id: snapshot.project.repository_id.clone(),
                        mode: "shared".into(),
                        base: "workspace".into(),
                    },
                    sources,
                }))
            }
            _ => return Ok(()),
        };
        let session = self
            .source
            .read(cx)
            .session
            .as_ref()
            .ok_or("No write access")?;
        let future = session.submit(snapshot.clone(), request);
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = future.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                let current = this.contexts.open
                    && this
                        .snapshot(cx)
                        .is_some_and(|now| Arc::ptr_eq(&snapshot, &now))
                    && this.card(&snapshot).is_some_and(|card| {
                        card.task_id == id && this.context_available(&snapshot, card)
                    });
                this.message = match result {
                    _ if !current => Some("Context changed. Review again"),
                    Ok(Response::Rules(rules)) if rules.project_id == snapshot.view.project_id => {
                        this.contexts.binding = Some(snapshot);
                        this.contexts.rules = Some(rules);
                        None
                    }
                    Ok(Response::Context(reply))
                        if this.contexts.bound(&snapshot)
                            && sent.as_ref().is_some_and(|sent| {
                                this.contexts.sources(&id, cx).is_ok_and(|sources| {
                                    sources
                                        .iter()
                                        .map(Source::line)
                                        .eq(sent.iter().cloned().map(Ok))
                                })
                            }) =>
                    {
                        this.contexts.plan = Some(reply);
                        None
                    }
                    Err(kind) => {
                        if matches!(kind, Kind::StaleRules | Kind::StaleRevision) {
                            this.contexts.invalidate();
                        }
                        Some(reason(kind))
                    }
                    _ => Some("Context changed. Review again"),
                };
                cx.notify();
            })
            .log_err();
        })
        .detach();
        Ok(())
    }

    pub(super) fn render_context(
        &self,
        snapshot: &Snapshot,
        route: &mut Route<Control>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        use ButtonAction::*;
        let label = |text| UiLanguage::label(cx, text);
        let draft = &self.contexts;
        let plan = draft.plan.as_ref().filter(|_| draft.bound(snapshot));
        let mut body = v_flex()
            .flex_none()
            .gap_2()
            .child(route.button(
                Control::Context(Back),
                Button::new(
                    "context-back",
                    label(if plan.is_some() {
                        "Edit context"
                    } else {
                        "Back to tasks"
                    }),
                ),
                window,
                cx,
            ))
            .child(
                Label::new(label(if plan.is_some() {
                    "Context preview"
                } else {
                    "Local context"
                }))
                .color(Color::Accent),
            );
        let Some(card) = self.card(snapshot) else {
            return body.child(Label::new(label("Task changed. Reopen the task")));
        };
        body = body.child(Label::new(format!("#{} · {}", card.task_id, card.title)).truncate());
        if let Some(reply) = plan {
            let plan = &reply.plan;
            let info = &reply.context;
            return body
                .child(Label::new(label("Preview only · No launch")).color(Color::Warning))
                .child(div().child(format!(
                    "{} · {} · {} · {}",
                    plan.agent,
                    plan.model.as_deref().unwrap_or_default(),
                    plan.policy,
                    plan.base
                )))
                .child(div().text_sm().child(format!(
                    "{} {} · {} B",
                    label("Rules revision"),
                    info.rules.rules_revision.0,
                    info.prompt_bytes
                )))
                .child(
                    div().text_sm().child(
                        info.target
                            .sha
                            .clone()
                            .unwrap_or_else(|| label("No Git SHA available").to_string()),
                    ),
                )
                .child(div().text_sm().child(
                    if info.access["network"] == false
                        && info.access["approval"] == "ask"
                        && info.verification["mode"] == "disabled"
                    {
                        label("Network disabled · Approval required · Checks disabled").to_string()
                    } else {
                        format!("{} · {}", info.access, info.verification)
                    },
                ))
                .child(
                    div()
                        .text_sm()
                        .child(format!("SHA-256 {}", info.prompt_sha256)),
                )
                .child(div().text_sm().child(plan.prompt.clone()));
        }
        let available = self.context_available(snapshot, card);
        body = body.child(div().child(format!(
            "{} · fixture · scripted · offline",
            label("Recipient")
        )));
        if !available {
            body = body.child(div().child(label("Context unsupported · Draft kept locally")));
        } else if let Some(rules) = &draft.rules {
            body = body.child(Label::new(format!(
                "{} {}",
                label("Rules revision"),
                rules.rules_revision.0
            )));
            if rules.enabled {
                body = body.child(div().text_sm().child(rules.text.clone()));
            }
        } else {
            body = body.child(route.button(
                Control::Context(Refresh),
                Button::new("rules", label("Refresh rules")),
                window,
                cx,
            ));
        }
        body = body.child(
            div()
                .text_sm()
                .child(label("Paste only redacted data. Commands will not run.")),
        );
        if let Some(items) = draft.entries.get(&card.task_id) {
            for (index, fragment) in items.iter().enumerate() {
                let text = fragment.output.read(cx).text(cx);
                body = body.child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().colors().element_background)
                        .child(
                            h_flex()
                                .justify_between()
                                .child(Label::new(label("Command")))
                                .child(route.button(
                                    Control::Context(Remove(index)),
                                    Button::new(("remove-source", index), label("Exclude")),
                                    window,
                                    cx,
                                )),
                        )
                        .child(h_flex().child(route.editor(
                            Control::Context(Field(index, false)),
                            &fragment.command,
                            window,
                            cx,
                        )))
                        .child(h_flex().child(route.editor(
                            Control::Context(Field(index, true)),
                            &fragment.output,
                            window,
                            cx,
                        )))
                        .child(div().text_sm().child(format!(
                            "{} B · SHA-256 {}",
                            text.len(),
                            text_hash(&text)
                        ))),
                );
            }
        }
        body = body.child(route.button(
            Control::Context(Add),
            Button::new("add-source", label("Add command output")),
            window,
            cx,
        ));
        if available && draft.bound(snapshot) {
            match draft.sources(&card.task_id, cx) {
                Ok(_) => {
                    body = body.child(
                        route.button(
                            Control::Context(Confirm),
                            Button::new("send-context", label("Send to Hub for preview"))
                                .style(ButtonStyle::Filled),
                            window,
                            cx,
                        ),
                    )
                }
                Err(error) => body = body.child(div().text_sm().child(label(error))),
            }
        }
        body
    }
}
