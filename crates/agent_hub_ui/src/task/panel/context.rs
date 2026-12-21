use super::super::context::{ContextDraft, Scope, digest, fixture_preview};
use super::*;
use std::collections::HashMap;

pub(super) struct Screen {
    pub draft: ContextDraft,
    editors: HashMap<usize, Entity<Editor>>,
}

impl Board {
    pub(super) fn keep_context(&mut self) {
        if let Some(mut screen) = self.context.take() {
            screen.draft.plan = None;
            self.contexts.insert(screen.draft.scope.project, screen);
        }
    }

    fn context_scope(&self, cx: &App) -> Option<Scope> {
        let project = self.client.project()?;
        Some(Scope {
            root: project.path,
            project: project.id,
            rules: self.client.rules_revision,
            buffer_version: 1,
            trusted: crate::subscription::hub_panel::enabled(cx)
                && project.access != Access::Revoked,
            writable: self.client.allowed(None),
            context: project.supports_context,
        })
    }

    pub(super) fn context_action(
        &mut self,
        control: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.context_scope(cx) else {
            self.context = None;
            return;
        };
        match control {
            Control::Context => {
                if let Some(screen) = self.contexts.remove(scope.project)
                    && scope.trusted
                    && scope.root == screen.draft.scope.root
                {
                    self.context = Some(screen);
                    self.root.focus(window, cx);
                    self.route.scroll.set_offset(Default::default());
                    return;
                }
                let draft = match ContextDraft::fixture(scope) {
                    Ok(draft) => draft,
                    Err(error) => {
                        self.message = Some(error);
                        return;
                    }
                };
                let mut editors = HashMap::new();
                for fragment in &draft.fragments {
                    let index = fragment.index;
                    let editor = field("Context fragment", 2, window, cx);
                    editor.update(cx, |editor, cx| {
                        editor.set_text(fragment.text.clone(), window, cx)
                    });
                    cx.subscribe(&editor, move |this, editor, event, cx| {
                        if matches!(event, EditorEvent::BufferEdited)
                            && let Some(screen) = this.context.as_mut()
                            && screen.editors.get(&index) == Some(&editor)
                        {
                            screen.draft.edit(index, editor.read(cx).text(cx));
                            this.message = None;
                            cx.notify();
                        }
                    })
                    .detach();
                    editors.insert(index, editor);
                }
                self.context = Some(Screen { draft, editors });
            }
            Control::ContextBack => {
                if let Some(screen) = self.context.as_mut()
                    && screen.draft.plan.is_some()
                {
                    screen.draft.plan = None;
                } else {
                    self.keep_context();
                }
            }
            Control::Exclude(index) => {
                if let Some(screen) = self.context.as_mut() {
                    screen.draft.exclude(index);
                    screen.editors.remove(&index);
                }
            }
            Control::Consent => {
                if let Some(screen) = self.context.as_mut() {
                    for (index, editor) in &screen.editors {
                        let current = editor.read(cx).text(cx);
                        if !screen
                            .draft
                            .fragments
                            .iter()
                            .any(|fragment| fragment.index == *index && fragment.text == current)
                        {
                            screen.draft.edit(*index, current);
                            self.message = Some("Context changed. Review again");
                            return;
                        }
                    }
                    self.message = screen.draft.confirm(&scope, fixture_preview).err();
                }
            }
            _ => return,
        }
        self.root.focus(window, cx);
        self.route.scroll.set_offset(Default::default());
    }

    pub(super) fn context_screen(
        &self,
        screen: &Screen,
        route: &mut Route,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let draft = &screen.draft;
        let mut body = v_flex()
            .gap_2()
            .flex_none()
            .child(route.button(
                Control::ContextBack,
                Button::new(
                    "context-back",
                    label(if draft.plan.is_some() {
                        "Edit context"
                    } else {
                        "Back to tasks"
                    }),
                ),
                window,
                cx,
            ))
            .child(
                Label::new(label(if draft.plan.is_some() {
                    "Context preview"
                } else {
                    "Local context"
                }))
                .color(Color::Accent),
            )
            .child(Label::new(format!(
                "{} · fixture · offline",
                label("Recipient")
            )))
            .child(Label::new(format!(
                "{} · {}",
                label("Confirmed copy"),
                draft.scope.root
            )))
            .child(
                Label::new(format!(
                    "{} · {} · {} {} · UTF-8",
                    label("Fragments"),
                    draft.fragments.len(),
                    draft.size(),
                    label("bytes")
                ))
                .color(Color::Muted),
            );
        if draft.fragments.iter().any(|fragment| fragment.unsaved()) {
            body = body.child(Label::new(label("Includes unsaved text")).color(Color::Warning));
        }
        let Some(current) = self.context_scope(cx) else {
            return body;
        };
        let error = self.message.or_else(|| draft.check(&current).err());
        if let Some(error) = error {
            body = body.child(
                div()
                    .child(label(error))
                    .text_color(cx.theme().status().warning),
            );
        }
        if let Some(prompt) = &draft.plan
            && error.is_none()
        {
            return body
                .child(Label::new(label("No Git SHA available")).color(Color::Muted))
                .child(Label::new(label("Preview only · No launch")).color(Color::Accent))
                .child(Label::new(format!(
                    "scripted · {} {} · {} B",
                    label("Rules revision"),
                    current.rules,
                    prompt.len()
                )))
                .child(div().child(label(
                    "Network disabled · Approval required · Checks disabled",
                )))
                .child(div().text_sm().child(format!("SHA-256 {}", digest(prompt))))
                .child(div().text_sm().child(prompt.clone()));
        }
        for fragment in &draft.fragments {
            let Some(editor) = screen.editors.get(&fragment.index) else {
                continue;
            };
            let data = &fragment.metadata;
            let value = |key: &str| {
                data.get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
            };
            let kind = match value("kind") {
                "selection" => "Selection",
                "file" => "File",
                "diagnostic" => "Diagnostic",
                "test" => "Test",
                "command" => "Command",
                _ => continue,
            };
            let mut location = fragment.path().to_string();
            if let (Some(start), Some(end)) = (data.get("start_line"), data.get("end_line")) {
                location.push_str(&format!(":{start}–{end}"));
            }
            let mut card = v_flex()
                .gap_1()
                .px_2()
                .py_2()
                .rounded_md()
                .bg(cx.theme().colors().element_background)
                .child(
                    h_flex()
                        .justify_between()
                        .child(Label::new(label(kind)).color(Color::Accent))
                        .child(route.button(
                            Control::Exclude(fragment.index),
                            Button::new(("exclude", fragment.index), label("Exclude")),
                            window,
                            cx,
                        )),
                );
            if !location.is_empty() {
                card = card.child(Label::new(location));
            }
            if fragment.unsaved() {
                card = card.child(Label::new(label("Unsaved buffer")).color(Color::Warning));
            }
            if let Some(disk) = fragment.disk
                && disk != fragment.text
            {
                card = card
                    .child(Label::new(label("On disk")).color(Color::Muted))
                    .child(div().text_sm().child(disk));
            }
            for (key, name) in [
                ("source", "Source"),
                ("code", "Code"),
                ("severity", "Severity"),
                ("module", "Module"),
                ("test_name", "Test"),
                ("build_system", "Build system"),
                ("command", "Command"),
                ("stack", "Stack"),
                ("exit_code", "Exit code"),
                ("redacted", "Redacted"),
                ("truncated", "Truncated"),
            ] {
                if let Some(detail) = data.get(key) {
                    let text = match detail {
                        serde_json::Value::String(value) => value.clone(),
                        serde_json::Value::Bool(flag) => {
                            label(if *flag { "Yes" } else { "No" }).to_string()
                        }
                        _ => detail.to_string(),
                    };
                    card = card.child(div().text_sm().child(format!("{} · {text}", label(name))));
                }
            }
            body = body.child(
                card.child(h_flex().child(route.editor(
                    Control::Fragment(fragment.index),
                    editor,
                    window,
                    cx,
                )))
                .child(
                    Label::new(format!("{} B · SHA-256", fragment.text.len()))
                        .size(LabelSize::Small),
                )
                .child(div().text_sm().child(digest(&fragment.text))),
            );
        }
        if draft.check(&current).is_ok() {
            body = body.child(
                route.button(
                    Control::Consent,
                    Button::new("context-confirm", label("Confirm context preview"))
                        .style(ButtonStyle::Filled),
                    window,
                    cx,
                ),
            );
        }
        body
    }
}
