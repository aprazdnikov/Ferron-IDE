use super::*;
use crate::context::{ContextDraft, DraftKey, Fragment, LIMIT, TOO_LONG};
use agent_hub::client::agent_hub::wire::context::{
    ContextPlan, Origin, Rules, RulesQuery, Source, text_hash,
};

const CHANGED: &str = "Context changed. Review again";
const RULES: &str = "Rules changed. Preview again";
const ISOLATED: &str = "Project rules require an isolated copy";
const UNSUPPORTED: &str = "Context unsupported · Draft kept locally";

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ButtonAction {
    Open,
    Back,
    Add,
    Remove(usize),
    Field(usize, bool),
    Confirm(u64),
    Refresh,
}

#[derive(Default)]
pub(super) struct Drafts {
    pub open: bool,
    scope: Option<DraftKey>,
    entries: HashMap<String, Vec<FieldsPair>>,
    binding: Option<Arc<Snapshot>>,
    rules: Option<Rules>,
    plan: Option<Box<ContextPlan>>,
    version: u64,
    over_limit: bool,
}

fn same_rules(a: &Rules, b: &Rules) -> bool {
    a.project_id == b.project_id
        && a.rules_revision.0 == b.rules_revision.0
        && a.enabled == b.enabled
        && a.text == b.text
        && a.isolate_new_tasks == b.isolate_new_tasks
        && a.git == b.git
        && a.workflow == b.workflow
}

fn key(snapshot: &Snapshot, id: &str) -> DraftKey {
    DraftKey::new(&snapshot.project, id)
}

struct FieldsPair {
    original: Option<Fragment>,
    command: Entity<Editor>,
    output: Entity<Editor>,
}

impl FieldsPair {
    fn new(saved: Option<&Fragment>, window: &mut Window, cx: &mut Context<Board>) -> Self {
        let command = field("Command", 1, window, cx);
        let output = field("Redacted output", 3, window, cx);
        if let Some(fragment) = saved {
            if let Origin::Command { command: name, .. } = &fragment.source.origin {
                command.update(cx, |editor, cx| editor.set_text(name.clone(), window, cx));
            }
            output.update(cx, |editor, cx| {
                editor.set_text(fragment.source.text.clone(), window, cx)
            });
        }
        for editor in [&command, &output] {
            // Restoring editor text can deliver a queued edit after rules were requested.
            let mut last_text = editor.read(cx).text(cx);
            cx.subscribe(editor, move |this, editor, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    let text = editor.read(cx).text(cx);
                    if text == last_text {
                        return;
                    }
                    last_text = text;
                    this.contexts.changed();
                    this.message = None;
                    this.keep_context(cx);
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            command,
            output,
            original: saved.cloned(),
        }
    }

    fn fragment(&self, index: usize, cx: &App) -> Fragment {
        let text = self.output.read(cx).text(cx);
        if let Some(mut fragment) = self.original.clone() {
            fragment.edit(text);
            fragment.index = index;
            if let Origin::Command { command, .. } = &mut fragment.source.origin {
                *command = self.command.read(cx).text(cx);
            }
            return fragment;
        }
        Fragment {
            index,
            disk: None,
            source: Source {
                sha256: text_hash(&text),
                text,
                unsaved: false,
                origin: Origin::Command {
                    command: self.command.read(cx).text(cx),
                    exit_code: None,
                    redacted: true,
                    truncated: false,
                    build_system: None,
                    stack: None,
                },
            },
        }
    }
}

impl Drafts {
    fn changed(&mut self) {
        self.plan = None;
        self.version = self.version.wrapping_add(1);
        self.over_limit = false;
    }
    fn invalidate(&mut self) {
        self.changed();
        self.rules = None;
        self.binding = None;
    }
    fn bound(&self, snapshot: &Snapshot) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|bound| std::ptr::eq(bound.as_ref(), snapshot))
    }
    fn input(&self, id: &str, cx: &App) -> ContextDraft {
        ContextDraft {
            fragments: self
                .entries
                .get(id)
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, fields)| fields.fragment(index, cx))
                .collect(),
        }
    }
}

impl Board {
    pub(super) fn has_context(&self, snapshot: &Snapshot, id: &str, cx: &App) -> bool {
        self.source
            .read(cx)
            .context_drafts
            .contains_key(&key(snapshot, id))
    }
    fn keep_context(&self, cx: &mut Context<Self>) {
        if !self.contexts.open {
            return;
        }
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        let Some(card) = self.card(&snapshot) else {
            return;
        };
        if self.contexts.scope.as_ref() != Some(&key(&snapshot, &card.task_id)) {
            return;
        }
        let draft = self.contexts.input(&card.task_id, cx);
        self.source.update(cx, |source, _| {
            source
                .context_drafts
                .insert(key(&snapshot, &card.task_id), draft);
        });
    }
    fn context_prompt(&self, card: &Card) -> Option<&str> {
        self.known
            .get(&card.task_id)
            .filter(|(revision, _)| revision.0 == card.revision.0)
            .and_then(|(_, fields)| fields.prompt.as_deref())
    }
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
        if self.contexts.binding.as_ref().is_some_and(|binding| {
            self.snapshot(cx)
                .is_none_or(|now| !Arc::ptr_eq(binding, &now))
        }) {
            self.contexts.invalidate();
        }
    }

    fn context_current(&self, snapshot: &Arc<Snapshot>, id: &str, version: u64, cx: &App) -> bool {
        self.contexts.open
            && self.contexts.version == version
            && self
                .snapshot(cx)
                .is_some_and(|now| Arc::ptr_eq(&now, snapshot))
            && self
                .card(snapshot)
                .is_some_and(|card| card.task_id == id && self.context_available(snapshot, card))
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
        let available = self.context_available(&snapshot, card);
        if action == Open {
            self.confirmation = None;
            self.contexts.scope = Some(key(&snapshot, &id));
            self.contexts.open = true;
            self.contexts.invalidate();
            let saved = self
                .source
                .read(cx)
                .context_drafts
                .get(&key(&snapshot, &id))
                .cloned();
            let fields = match saved {
                Some(draft) => draft
                    .fragments
                    .iter()
                    .map(|fragment| FieldsPair::new(Some(fragment), window, cx))
                    .collect(),
                None => vec![FieldsPair::new(None, window, cx)],
            };
            self.contexts.entries.clear();
            self.contexts.entries.insert(id.clone(), fields);
        }
        if !self.contexts.open || self.contexts.scope.as_ref() != Some(&key(&snapshot, &id)) {
            return Err(CHANGED);
        }
        if matches!(action, Add | Remove(_)) {
            let fields = self.contexts.entries.get_mut(&id).ok_or(CHANGED)?;
            match action {
                Add => fields.push(FieldsPair::new(None, window, cx)),
                Remove(index) if index < fields.len() => {
                    fields.remove(index);
                }
                _ => return Err(CHANGED),
            }
            self.contexts.changed();
            self.keep_context(cx);
            return Ok(());
        }
        if !available {
            return Ok(());
        }
        let sent = match action {
            Open | Refresh => {
                self.contexts.invalidate();
                None
            }
            Confirm(version) => {
                if !self.context_current(&snapshot, &id, version, cx)
                    || !self.contexts.bound(&snapshot)
                    || self.contexts.over_limit
                {
                    return Err(CHANGED);
                }
                let draft = self.contexts.input(&id, cx);
                let rules = self.contexts.rules.as_ref().ok_or(RULES)?;
                if rules.isolate_new_tasks {
                    return Err(ISOLATED);
                }
                let prompt = self.context_prompt(card).unwrap_or_default();
                if draft.prompt_bytes(prompt)? > LIMIT {
                    return Err(TOO_LONG);
                }
                Some(draft.lines()?)
            }
            _ => return Ok(()),
        };
        let version = self.contexts.version;
        let session = self
            .source
            .read(cx)
            .session
            .as_ref()
            .ok_or("No write access")?;
        let future = session.submit(
            snapshot.clone(),
            Command::Rules(RulesQuery {
                project_id: snapshot.view.project_id.clone(),
            }),
        );
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let next = this
                .update(cx, |this, cx| {
                    this.busy = false;
                    cx.notify();
                    if !this.context_current(&snapshot, &id, version, cx) {
                        this.message = Some(CHANGED);
                        return None;
                    }
                    let rules = match result {
                        Ok(Response::Rules(rules))
                            if rules.project_id == snapshot.view.project_id =>
                        {
                            rules
                        }
                        other => {
                            this.contexts.invalidate();
                            this.message = Some(other.err().map(reason).unwrap_or(CHANGED));
                            return None;
                        }
                    };
                    let equal = this
                        .contexts
                        .rules
                        .as_ref()
                        .is_some_and(|shown| same_rules(shown, &rules));
                    let isolated = rules.isolate_new_tasks;
                    this.contexts.binding = Some(snapshot.clone());
                    this.contexts.rules = Some(rules);
                    let lines = sent.as_ref()?;
                    if !equal || isolated {
                        this.message = Some(if isolated { ISOLATED } else { RULES });
                        this.contexts.changed();
                        return None;
                    }
                    let draft = this.contexts.input(&id, cx);
                    if draft.lines().as_ref() != Ok(lines) {
                        this.message = Some(CHANGED);
                        return None;
                    }
                    let card = this.card(&snapshot)?;
                    let prompt = this.context_prompt(card).unwrap_or_default();
                    let request = match draft.request(
                        snapshot.view.project_id.clone(),
                        snapshot.project.repository_id.clone(),
                        id.clone(),
                        card.revision,
                        this.contexts.rules.as_ref()?.rules_revision,
                        prompt,
                    ) {
                        Ok(request) => request,
                        Err(message) => {
                            this.message = Some(message);
                            return None;
                        }
                    };
                    let session = this.source.read(cx).session.as_ref()?;
                    this.busy = true;
                    Some(session.submit(snapshot.clone(), Command::Context(Box::new(request))))
                })
                .log_err()
                .flatten();
            let Some(next) = next else {
                return;
            };
            let result = next.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.contexts.plan = None;
                this.message =
                    match result {
                        _ if !this.context_current(&snapshot, &id, version, cx)
                            || !this.contexts.bound(&snapshot)
                            || this.contexts.input(&id, cx).lines().ok() != sent =>
                        {
                            Some(CHANGED)
                        }
                        Ok(Response::Context(reply))
                            if reply.context.target.actual_root == snapshot.project.actual_root
                                && this.contexts.rules.as_ref().is_some_and(|rules| {
                                    same_rules(rules, &reply.context.rules)
                                }) =>
                        {
                            this.contexts.plan = Some(reply);
                            None
                        }
                        Err(Kind::LimitExceeded) => {
                            this.contexts.over_limit = true;
                            Some(TOO_LONG)
                        }
                        Err(kind) => {
                            this.contexts.invalidate();
                            Some(reason(kind))
                        }
                        _ => {
                            this.contexts.invalidate();
                            Some(CHANGED)
                        }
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
        if draft.scope.as_ref() != Some(&key(snapshot, &card.task_id)) {
            return body.child(Label::new(label(CHANGED)));
        }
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
                        "{} · {}",
                        label("Provider"),
                        plan.provider
                            .as_deref()
                            .unwrap_or_else(|| label("No external provider"))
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
            body = body.child(div().child(label(UNSUPPORTED)));
        } else if let Some(rules) = &draft.rules {
            body = body.child(Label::new(format!(
                "{} {}",
                label("Rules revision"),
                rules.rules_revision.0
            )));
            if rules.isolate_new_tasks {
                body = body.child(div().child(label(ISOLATED))).child(route.button(
                    Control::Context(Refresh),
                    Button::new("rules", label("Refresh rules")),
                    window,
                    cx,
                ));
            }
            for policy in [&rules.git, &rules.workflow].into_iter().flatten() {
                body = body.child(div().text_sm().child(policy.to_string()));
            }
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
                let data = fragment.fragment(index, cx);
                let location = data.location();
                let text = &data.source.text;
                body = body.child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().colors().element_background)
                        .child(
                            h_flex()
                                .justify_between()
                                .child(Label::new(label(data.kind())))
                                .child(route.button(
                                    Control::Context(Remove(index)),
                                    Button::new(("remove-source", index), label("Exclude")),
                                    window,
                                    cx,
                                )),
                        )
                        .when(!location.is_empty(), |card| {
                            card.child(div().text_sm().child(location))
                                .child(Label::new(label(data.disk_status())).color(Color::Muted))
                        })
                        .when(data.source.unsaved, |card| {
                            card.child(Label::new(label("Unsaved buffer")).color(Color::Warning))
                        })
                        .when(
                            matches!(data.source.origin, Origin::Command { .. }),
                            |card| {
                                card.child(h_flex().child(route.editor(
                                    Control::Context(Field(index, false)),
                                    &fragment.command,
                                    window,
                                    cx,
                                )))
                            },
                        )
                        .child(h_flex().child(route.editor(
                            Control::Context(Field(index, true)),
                            &fragment.output,
                            window,
                            cx,
                        )))
                        .child(div().text_sm().child(format!(
                            "{} B · SHA-256 {}",
                            text.len(),
                            data.source.sha256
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
        let input = draft.input(&card.task_id, cx);
        let prompt = self.context_prompt(card);
        let message = match input.prompt_bytes(prompt.unwrap_or_default()) {
            Ok(bytes) => {
                let exact = prompt.is_some()
                    && draft.rules.as_ref().is_some_and(|rules| {
                        !rules.enabled && rules.git.is_none() && rules.workflow.is_none()
                    });
                body = body.child(div().text_sm().child(format!(
                    "{} {} B · {} {} / {LIMIT} B",
                    label("Fragments"),
                    input.size(),
                    label(if exact { "Plan size" } else { "Plan at least" }),
                    bytes
                )));
                (bytes > LIMIT || draft.over_limit).then_some(TOO_LONG)
            }
            Err(error) => Some(error),
        };
        if let Some(message) = message {
            if self.message != Some(message) {
                body = body.child(div().text_sm().child(label(message)));
            }
        } else if available
            && draft.bound(snapshot)
            && draft
                .rules
                .as_ref()
                .is_some_and(|rules| !rules.isolate_new_tasks)
        {
            body = body.child(
                route.button(
                    Control::Context(Confirm(draft.version)),
                    Button::new("send-context", label("Send to Hub for preview"))
                        .style(ButtonStyle::Filled),
                    window,
                    cx,
                ),
            );
        }
        body
    }
}
