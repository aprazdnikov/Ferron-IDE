use super::*;
use agent_hub::client::agent_hub::tasks::unexpired;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Key {
    task: String,
    token: RunToken,
    request: String,
    content: Arc<serde_json::Value>,
    deadline: String,
    kind: Decision,
}

impl Key {
    pub(super) fn from_pending(item: &Pending) -> Option<Self> {
        if item.details_error.is_some() {
            return None;
        }
        item.revision?;
        let mut content = serde_json::to_value(item).log_err()?;
        // A queue mutation changes the task revision without replacing the question.
        content.as_object_mut()?.remove("revision");
        Some(Self {
            task: item.task_id.clone(),
            token: item.run_token.clone(),
            request: item.request_id.clone(),
            content: Arc::new(content),
            deadline: item.deadline.clone(),
            kind: item.kind,
        })
    }
    fn pending<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a Pending> {
        if !snapshot.interactions
            || !snapshot
                .view
                .active
                .iter()
                .any(|entry| entry.task_id == self.task && entry.run_token == self.token)
        {
            return None;
        }
        snapshot.view.pending.iter().find(|item| {
            item.request_id == self.request && Self::from_pending(item).as_ref() == Some(self)
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Action {
    Open(Key),
    Close,
    Allow(Key, bool),
    Choose(Key, usize, usize),
    Input(usize),
    Submit(Key),
}

pub(super) struct FormState {
    key: Key,
    inputs: Vec<Option<Entity<Editor>>>,
    choices: Vec<Vec<usize>>,
}

impl Board {
    pub(super) fn reconcile_inbox(&mut self, cx: &App) {
        if let Some(form) = &self.inbox
            && let Some(now) = self.snapshot(cx)
            && form.key.pending(&now).is_none()
        {
            self.inbox = None;
        }
    }

    pub(super) fn decision(
        &mut self,
        action: Action,
        snapshot: Arc<Snapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let key = match &action {
            Action::Close => {
                self.inbox = None;
                self.root.focus(window, cx);
                return Ok(());
            }
            Action::Input(_) => return Ok(()),
            Action::Open(key)
            | Action::Choose(key, ..)
            | Action::Submit(key)
            | Action::Allow(key, _) => key,
        };
        let item = key
            .pending(&snapshot)
            .filter(|item| unexpired(item))
            .ok_or("Decision unavailable or expired")?;
        if matches!(action, Action::Open(_)) {
            self.inbox = Some(FormState {
                key: key.clone(),
                inputs: item
                    .questions
                    .iter()
                    .map(|question| {
                        question
                            .free_input
                            .then(|| field("Your answer", 2, window, cx))
                    })
                    .collect(),
                choices: vec![Vec::new(); item.questions.len()],
            });
            self.root.focus(window, cx);
            self.route.scroll.set_offset(Default::default());
            return Ok(());
        }
        let missing = "Decision unavailable or expired";
        let form = self
            .inbox
            .as_mut()
            .filter(|form| form.key == *key)
            .ok_or(missing)?;
        let operation_id = OperationId(Uuid::new_v4());
        let project_id = snapshot.view.project_id.clone();
        let task_id = key.task.clone();
        let request_id = key.request.clone();
        let run_token = key.token.clone();
        let expected_revision = item.revision.ok_or(missing)?;
        let (command, text) = match action {
            Action::Allow(_, allow) if item.kind == Decision::Approval => (
                Command::Approve(Approve {
                    project_id,
                    task_id,
                    request_id,
                    run_token,
                    expected_revision,
                    operation_id,
                    allow,
                }),
                String::new(),
            ),
            Action::Choose(_, index, option) => {
                let question = item.questions.get(index).ok_or(missing)?;
                question.options.get(option).ok_or(missing)?;
                let choices = form.choices.get_mut(index).ok_or(missing)?;
                if choices.contains(&option) {
                    choices.retain(|entry| *entry != option)
                } else {
                    if !question.multiple {
                        choices.clear()
                    }
                    choices.push(option)
                }
                if let Some(Some(input)) = form.inputs.get(index) {
                    input.update(cx, |editor, cx| editor.set_text("", window, cx))
                }
                return Ok(());
            }
            Action::Submit(_)
                if item.kind == Decision::Question && (1..=8).contains(&item.questions.len()) =>
            {
                let mut answers = Vec::new();
                for (index, question) in item.questions.iter().enumerate() {
                    let typed = form
                        .inputs
                        .get(index)
                        .and_then(Option::as_ref)
                        .map(|input| input.read(cx).text(cx))
                        .unwrap_or_default();
                    let answer = if typed.trim().is_empty() {
                        form.choices
                            .get(index)
                            .ok_or(missing)?
                            .iter()
                            .filter_map(|choice| question.options.get(*choice))
                            .map(|choice| choice.label.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    } else {
                        typed
                    };
                    if answer.trim().is_empty() || answer.len() > 16384 {
                        return Err("Answer each question within 16,384 UTF-8 bytes");
                    }
                    answers.push(answer);
                }
                let text = answers.join("\n");
                let answer = if answers.len() == 1 {
                    QuestionReply::Single(text.clone())
                } else {
                    QuestionReply::Group(answers)
                };
                (
                    Command::Answer(Answer {
                        project_id,
                        task_id,
                        request_id,
                        run_token,
                        expected_revision,
                        operation_id,
                        answer,
                    }),
                    text,
                )
            }
            _ => return Err(missing),
        };
        self.root.focus(window, cx);
        self.send_queue(snapshot, command, text, cx)
    }

    pub(super) fn render_inbox(
        &self,
        snapshot: &Snapshot,
        route: &mut Route<Control>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let label = |text| UiLanguage::label(cx, text);
        let mut body = v_flex().flex_none().gap_2();
        macro_rules! button {
            ($action:expr,$text:expr,$selected:expr) => {{
                let id = ("hub-decision", route.stops.len());
                body = body.child(route.button(
                    Control::Decision($action),
                    Button::new(id, $text).toggle_state($selected),
                    window,
                    cx,
                ));
            }};
        }
        button!(Action::Close, label("Back to tasks"), false);
        let Some(form) = &self.inbox else { return body };
        let key = &form.key;
        let Some(item) = key.pending(snapshot).filter(|item| unexpired(item)) else {
            return body.child(Label::new(label("Decision unavailable or expired")));
        };
        body =
            body.child(Label::new(format!("#{} · {}", key.task, item.text)).color(Color::Accent));
        for (name, value) in [
            ("Initiated by", item.initiator.as_deref()),
            ("Working directory", item.cwd.as_deref()),
            ("Requested tool", item.tool.as_deref()),
            ("Requested action", item.command.as_deref()),
            ("Respond by", Some(item.deadline.as_str())),
        ] {
            if let Some(value) = value {
                body = body
                    .child(Label::new(label(name)).color(Color::Muted))
                    .child(Label::new(value.to_owned()))
            }
        }
        match item.kind {
            Decision::Approval => {
                button!(Action::Allow(key.clone(), false), label("Deny"), false);
                if item
                    .command
                    .as_ref()
                    .is_some_and(|text| !text.trim().is_empty())
                    && item.cwd.is_some()
                    && item.initiator.is_some()
                {
                    button!(
                        Action::Allow(key.clone(), true),
                        label("Allow this request once"),
                        false
                    );
                }
            }
            Decision::Question => {
                for (index, question) in item.questions.iter().enumerate() {
                    body = body
                        .child(Label::new(question.header.clone()).color(Color::Accent))
                        .child(Label::new(question.text.clone()));
                    if question.multiple {
                        body = body.child(Label::new(label("Select one or more options")))
                    }
                    for (position, choice) in question.options.iter().enumerate() {
                        button!(
                            Action::Choose(key.clone(), index, position),
                            choice.label.clone(),
                            form.choices
                                .get(index)
                                .is_some_and(|choices| choices.contains(&position))
                        );
                        body =
                            body.child(Label::new(choice.description.clone()).color(Color::Muted));
                    }
                    if let Some(Some(input)) = form.inputs.get(index) {
                        body = body
                            .child(Label::new(label("Typed answer replaces selected options")))
                            .child(route.editor(
                                Control::Decision(Action::Input(index)),
                                input,
                                window,
                                cx,
                            ));
                    }
                }
                button!(Action::Submit(key.clone()), label("Send answers"), false);
            }
            _ => {}
        }
        body
    }
}

#[test]
fn incomplete_request_cannot_reuse_a_draft_even_with_revision() -> anyhow::Result<()> {
    let mut request = serde_json::json!({
        "task_id":"t", "run_token":"live1", "request_id":"question", "kind":"question",
        "text":"Question", "deadline":"2030-12-18T12:00:00Z", "revision":"2"
    });
    let key = |value| serde_json::from_value(value).map(|item| Key::from_pending(&item));
    let original = key(request.clone())?;
    assert!(original.is_some());
    request["revision"] = "3".into();
    assert!(original == key(request.clone())?);
    request["text"] = "Replacement".into();
    assert!(original != key(request.clone())?);
    request["details_error"] = "limit_exceeded".into();
    assert!(key(request)?.is_none());
    Ok(())
}

#[test]
fn telegram_answer_closes_prompt() -> anyhow::Result<()> {
    let mut snapshot = decision_snapshot()?;
    let key = snapshot
        .view
        .pending
        .first()
        .and_then(Key::from_pending)
        .ok_or_else(|| anyhow::anyhow!("missing request"))?;
    assert!(key.pending(&snapshot).is_some());
    snapshot.view.pending.clear();
    assert!(!snapshot.view.active.is_empty());
    assert!(key.pending(&snapshot).is_none());
    Ok(())
}
