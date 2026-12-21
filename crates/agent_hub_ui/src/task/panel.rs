use super::{Access, Draft, Section, TestClient};
use crate::memory::{field, input};
use editor::{Editor, EditorEvent};
use gpui::Entity;
use settings::UiLanguage;
use ui::prelude::*;

pub(crate) struct Board {
    client: TestClient,
    search: Entity<Editor>,
    title: Entity<Editor>,
    prompt: Entity<Editor>,
    isolated: bool,
    editing: bool,
    task: Option<u32>,
    archive: bool,
    invalid: bool,
}

impl Board {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (search, title, prompt) = Self::editors(window, cx);
        Self {
            client: TestClient::new(),
            search,
            title,
            prompt,
            isolated: true,
            editing: false,
            task: None,
            archive: false,
            invalid: false,
        }
    }

    fn editors(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Editor>, Entity<Editor>, Entity<Editor>) {
        let search = field("Find tasks", 1, window, cx);
        let title = field("Task title", 1, window, cx);
        let prompt = field("Task instructions", 3, window, cx);
        cx.subscribe(&search, |_, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        })
        .detach();
        for editor in [&title, &prompt] {
            cx.subscribe(editor, |this, _, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) && this.editing {
                    let draft = this.draft(cx);
                    if this.client.drafts.get(&(this.client.project_id, this.task)) != Some(&draft)
                    {
                        this.client.save_local(this.task, draft);
                        this.invalid = false;
                    }
                    cx.notify();
                }
            })
            .detach();
        }
        (search, title, prompt)
    }

    fn draft(&self, cx: &App) -> Draft {
        Draft {
            title: self.title.read(cx).text(cx),
            prompt: self.prompt.read(cx).text(cx),
            isolated: self.isolated,
        }
    }

    fn edit(&mut self, task: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.client.allowed(task) {
            return;
        }
        self.task = task;
        self.editing = true;
        self.invalid = false;
        self.client.plan = None;
        let draft = self
            .client
            .drafts
            .get(&(self.client.project_id, task))
            .cloned()
            .unwrap_or_else(|| Draft {
                title: task
                    .and_then(|id| self.client.card(id))
                    .map_or("", |card| card.title)
                    .into(),
                prompt: if task.is_some() {
                    "Edit sample".into()
                } else {
                    String::new()
                },
                isolated: task.is_none(),
            });
        self.isolated = draft.isolated;
        self.title.update(cx, |editor, cx| {
            editor.set_text(draft.title, window, cx);
            editor.set_read_only(task.is_some());
        });
        self.prompt
            .update(cx, |editor, cx| editor.set_text(draft.prompt, window, cx));
        cx.notify();
    }

    fn reset_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = false;
        self.task = None;
        self.client.plan = None;
        self.invalid = false;
        // A cleared editor can still restore the previous project's text through Undo.
        (self.search, self.title, self.prompt) = Self::editors(window, cx);
        cx.notify();
    }

    fn form(&self, cx: &Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let mut form = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(Label::new(label("Local draft")).weight(gpui::FontWeight::SEMIBOLD))
                    .child(
                        Button::new("back", label("Back to tasks"))
                            .disabled(self.client.access != Access::Online)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.client.save_local(this.task, this.draft(cx));
                                this.reset_form(window, cx);
                            })),
                    ),
            )
            .child(input(&self.title, cx))
            .child(input(&self.prompt, cx))
            .child(
                Label::new(format!(
                    "{} · fixture    {} · scripted",
                    label("Task agent"),
                    label("Model")
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                Label::new(format!(
                    "{} · offline    {} · default",
                    label("Rules profile"),
                    label("Mode")
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                Button::new(
                    "copy-mode",
                    label(if self.isolated {
                        "Isolated copy"
                    } else {
                        "Current workspace"
                    }),
                )
                .toggle_state(self.isolated)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.isolated = !this.isolated;
                    this.client.save_local(this.task, this.draft(cx));
                    cx.notify();
                })),
            );
        if self.client.allowed(self.task) {
            form = form.child(
                Button::new("preview", label("Preview plan"))
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.client.save_local(this.task, this.draft(cx));
                        this.client.preview(this.task);
                        this.invalid = this.client.current_plan(this.task).is_none();
                        cx.notify();
                    })),
            );
        }
        if self.invalid {
            form = form.child(
                Label::new(label("Enter a title and instructions within Hub limits"))
                    .color(Color::Warning),
            );
        }
        if let Some(plan) = self
            .client
            .current_plan(self.task)
            .filter(|plan| plan.draft == self.draft(cx))
        {
            let revision = plan.revision.map_or_else(
                || label("New task").to_owned(),
                |revision| format!("{} {revision}", label("Revision")),
            );
            form = form.child(
                v_flex()
                    .p_2()
                    .rounded_md()
                    .gap_1()
                    .bg(cx.theme().colors().element_background)
                    .child(Label::new(label("Plan preview")).color(Color::Accent))
                    .child(Label::new(plan.draft.title.clone()).truncate())
                    .child(Label::new(plan.draft.prompt.clone()))
                    .child(Label::new(label(if plan.draft.isolated {
                        "Isolated copy"
                    } else {
                        "Current workspace"
                    })))
                    .child(
                        Label::new(format!(
                            "{revision} · {} {}",
                            label("Rules revision"),
                            plan.rules_revision
                        ))
                        .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(format!("{} · default", label("Effort"))).size(LabelSize::Small),
                    )
                    .child(Label::new(plan.allowed_actions.join(", ")).color(Color::Muted)),
            );
        }
        form
    }
}

impl Render for Board {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let mut body = v_flex()
            .id("test-board")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .pb_3()
            .gap_2()
            .child(
                Label::new(label("Test client · No data sent"))
                    .color(Color::Warning)
                    .size(LabelSize::Small),
            );
        if self.client.access == Access::Revoked {
            return body.child(Label::new(label("Project access revoked")));
        }
        let online = self.client.access == Access::Online;
        body = body.child(
            h_flex()
                .justify_between()
                .child(
                    Button::new(
                        "connection",
                        label(if online { "Disconnect" } else { "Reconnect" }),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.client
                            .set_access(if this.client.access == Access::Online {
                                Access::Offline
                            } else {
                                Access::Online
                            });
                        this.invalid = false;
                        cx.notify();
                    })),
                )
                .child(
                    Button::new("revoke", label("Revoke access")).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.client.set_access(Access::Revoked);
                            this.reset_form(window, cx);
                        },
                    )),
                ),
        );
        if !online {
            body = body.child(
                Label::new(label("Offline · Draft kept in this window")).color(Color::Muted),
            );
        }
        body = body.child(
            h_flex()
                .gap_1()
                .children(self.client.projects.iter().map(|project| {
                    let id = project.id;
                    Button::new(id, project.path)
                        .toggle_state(id == self.client.project_id)
                        .disabled(!online)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.client.access != Access::Online || this.client.project_id == id
                            {
                                return;
                            }
                            if this.editing {
                                this.client.save_local(this.task, this.draft(cx));
                            }
                            this.client.select(id);
                            this.archive = false;
                            this.reset_form(window, cx);
                        }))
                })),
        );
        if self.editing {
            return body.child(self.form(cx));
        }
        if !online {
            return body;
        }
        body = body.child(
            h_flex().gap_1().child(input(&self.search, cx)).child(
                Button::new("archive", label("Archive"))
                    .toggle_state(self.archive)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.archive = !this.archive;
                        cx.notify();
                    })),
            ),
        );
        if self.client.allowed(None) {
            body = body.child(
                Button::new("draft", label("New task"))
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(|this, _, window, cx| this.edit(None, window, cx))),
            );
        }
        let cards = self
            .client
            .visible(&self.search.read(cx).text(cx), self.archive);
        if cards.is_empty() {
            return body.child(Label::new(label("No items in this list")).color(Color::Muted));
        }
        for (section, title) in [
            (Section::Attention, "Needs attention"),
            (Section::Running, "In progress"),
            (Section::Queue, "Task queue"),
            (Section::Ready, "Ready results"),
            (Section::History, "Task history"),
        ] {
            let group = cards
                .iter()
                .filter(|card| card.section == section)
                .collect::<Vec<_>>();
            if group.is_empty() {
                continue;
            }
            body = body.child(
                Label::new(format!("{} · {}", label(title), group.len()))
                    .weight(gpui::FontWeight::SEMIBOLD),
            );
            for card in group {
                let id = card.id;
                let mut row = v_flex()
                    .flex_none()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().colors().element_background)
                    .child(Label::new(format!("#{id}  {}", card.title)).truncate());
                if let Some(reason) = card.wait_reason {
                    row = row.child(
                        Label::new(label(reason))
                            .color(Color::Warning)
                            .size(LabelSize::Small),
                    );
                }
                let mut step = None;
                for attempt in &card.attempts {
                    if step != Some(attempt.step) {
                        step = Some(attempt.step);
                        row = row.child(
                            Label::new(format!("{} {}", label("Saved step"), attempt.step))
                                .size(LabelSize::Small)
                                .color(Color::Accent),
                        );
                    }
                    row = row.child(
                        Label::new(format!(
                            "{} {} · {}",
                            label("Attempt"),
                            attempt.run,
                            label(attempt.state)
                        ))
                        .size(LabelSize::Small),
                    );
                }
                if self.client.allowed(Some(id)) {
                    row = row.child(
                        Button::new(("open-draft", id as usize), label("Draft and preview"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit(Some(id), window, cx)
                            })),
                    );
                }
                body = body.child(row);
            }
        }
        body
    }
}
