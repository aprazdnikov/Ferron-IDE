use super::{Access, Action, Draft, LIMIT, Options, STALE, Section, TestClient};
use crate::memory::{field, input};
use editor::{Editor, EditorEvent};
use gpui::{Entity, FocusHandle, Focusable, ScrollAnchor, ScrollHandle};
use settings::UiLanguage;
use ui::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Connection,
    Revoke,
    Project(&'static str),
    Grant,
    Search,
    Archive,
    New,
    Card(u32),
    Back,
    Title,
    Prompt,
    Run(u32),
    SwitchStep,
    Create,
    Launch,
    Settings,
    Reconcile,
    Refresh,
    Save,
    Preview,
}

struct Stop {
    control: Control,
    focus: FocusHandle,
    anchor: ScrollAnchor,
}

#[derive(Default)]
struct Route {
    stops: Vec<Stop>,
    previous: Vec<Stop>,
    scroll: ScrollHandle,
}

impl Route {
    fn button(
        &mut self,
        control: Control,
        button: Button,
        window: &Window,
        cx: &Context<Board>,
    ) -> impl IntoElement + use<> {
        let focus = self
            .previous
            .iter()
            .find(|stop| stop.control == control)
            .map_or_else(|| cx.focus_handle(), |stop| stop.focus.clone());
        let anchor = ScrollAnchor::for_handle(self.scroll.clone());
        let focused = focus.is_focused(window);
        self.stops.push(Stop {
            control,
            focus: focus.clone(),
            anchor: anchor.clone(),
        });
        div()
            .id(("task-control", self.stops.len()))
            .anchor_scroll(Some(anchor))
            .rounded_md()
            .border_1()
            .border_color(if focused {
                cx.theme().colors().border_focused
            } else {
                gpui::transparent_black()
            })
            .child(button.track_focus(&focus).on_click(
                cx.listener(move |this, _, window, cx| this.activate(control, window, cx)),
            ))
    }

    fn editor(
        &mut self,
        control: Control,
        editor: &Entity<Editor>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let focus = editor.focus_handle(cx);
        let anchor = ScrollAnchor::for_handle(self.scroll.clone());
        let focused = focus.contains_focused(window, cx);
        self.stops.push(Stop {
            control,
            focus,
            anchor: anchor.clone(),
        });
        div()
            .flex_1()
            .min_w_0()
            .id(("task-control", self.stops.len()))
            .anchor_scroll(Some(anchor))
            .rounded_md()
            .border_1()
            .border_color(if focused {
                cx.theme().colors().border_focused
            } else {
                gpui::transparent_black()
            })
            .child(input(editor, cx))
    }
}

pub(crate) struct Board {
    client: TestClient,
    search: Entity<Editor>,
    title: Entity<Editor>,
    prompt: Entity<Editor>,
    source_run: Option<u32>,
    editing: bool,
    task: Option<u32>,
    archive: bool,
    message: Option<&'static str>,
    root: FocusHandle,
    route: Route,
    _keys: gpui::Subscription,
}

impl Board {
    pub(crate) fn new(root: FocusHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (search, title, prompt) = Self::editors(window, cx);
        let listener = cx.listener(|this, event: &gpui::KeystrokeEvent, window, cx| {
            if this.root.contains_focused(window, cx)
                && super::super::subscription::hub_panel::enabled(cx)
            {
                this.key(&event.keystroke, window, cx);
            }
        });
        Self {
            client: TestClient::new(),
            search,
            title,
            prompt,
            source_run: None,
            editing: false,
            task: None,
            archive: false,
            message: None,
            root,
            route: Route::default(),
            _keys: cx.intercept_keystrokes(listener),
        }
    }

    fn key(&mut self, key: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = key.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt || modifiers.function {
            return;
        }
        let stops = &self.route.stops;
        let current = stops
            .iter()
            .position(|stop| stop.focus.contains_focused(window, cx));
        let control = current
            .and_then(|index| stops.get(index))
            .map(|stop| stop.control);
        match key.key.as_str() {
            "escape" if self.editing => self.activate(Control::Back, window, cx),
            "escape" if !self.search.read(cx).text(cx).is_empty() => {
                self.search
                    .update(cx, |editor, cx| editor.set_text("", window, cx));
                self.root.focus(window, cx);
            }
            "enter" if !modifiers.shift => {
                let Some(control) = control else {
                    return;
                };
                self.activate(control, window, cx);
            }
            "up" | "down" if control == Some(Control::Prompt) => return,
            "tab" | "up" | "down" if !stops.is_empty() => {
                let backwards = key.key == "up" || key.key == "tab" && modifiers.shift;
                let next = if backwards {
                    current
                        .unwrap_or(0)
                        .checked_sub(1)
                        .unwrap_or(stops.len() - 1)
                } else {
                    current.map_or(0, |index| (index + 1) % stops.len())
                };
                if let Some(stop) = stops.get(next) {
                    stop.focus.focus(window, cx);
                    stop.anchor.scroll_to(window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn activate(&mut self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        match control {
            Control::Project(id) => {
                if self.client.project_id != id {
                    self.keep(cx);
                    self.client.select(id);
                    self.archive = false;
                    self.reset_form(window, cx);
                }
            }
            Control::Grant => {
                self.client.grant();
                self.root.focus(window, cx);
            }
            Control::Revoke => {
                self.client.set_access(Access::Revoked);
                self.reset_form(window, cx);
            }
            Control::Connection => {
                self.keep(cx);
                self.client
                    .set_access(if self.client.access() == Access::Online {
                        Access::Offline
                    } else {
                        Access::Online
                    });
                self.root.focus(window, cx);
            }
            Control::New => self.edit(None, window, cx),
            Control::Card(id) => self.edit(Some(id), window, cx),
            Control::Search => {
                let first = self
                    .client
                    .visible(&self.search.read(cx).text(cx), self.archive)
                    .into_iter()
                    .find(|card| self.client.allowed(Some(card.id)))
                    .map(|card| card.id);
                if let Some(id) = first {
                    self.edit(Some(id), window, cx);
                }
            }
            Control::Archive => {
                self.archive = !self.archive;
            }
            Control::Back => {
                self.keep(cx);
                self.reset_form(window, cx);
            }
            Control::Title => self.prompt.focus_handle(cx).focus(window, cx),
            Control::SwitchStep => {
                self.source_run = if self.source_run.is_some() {
                    None
                } else {
                    self.task
                        .and_then(|id| self.client.card(id))
                        .and_then(|card| card.attempts.last())
                        .map(|attempt| attempt.run)
                };
                let hint = if self.source_run.is_some() {
                    "Retry instructions (optional)"
                } else {
                    "Continuation instructions"
                };
                self.prompt.update(cx, |editor, cx| {
                    editor.set_placeholder_text(UiLanguage::label(cx, hint), window, cx)
                });
                self.keep(cx);
                self.prompt.focus_handle(cx).focus(window, cx);
            }
            Control::Run(run) => {
                self.source_run = Some(run);
                self.keep(cx);
            }
            Control::Refresh => {
                if let Some(id) = self.task
                    && let Some(project) = self.client.project_mut()
                {
                    project.revisions.remove(&id);
                }
                self.keep(cx);
                self.root.focus(window, cx);
            }
            Control::Launch | Control::Reconcile | Control::Create => {
                let result = match control {
                    Control::Reconcile => self.client.reconcile(),
                    Control::Launch => self
                        .task
                        .ok_or(super::DENIED)
                        .and_then(|id| self.client.launch(id)),
                    _ => {
                        self.keep(cx);
                        self.client.create()
                    }
                };
                match result {
                    Ok(id) => {
                        self.reset_form(window, cx);
                        self.edit(Some(id), window, cx);
                    }
                    Err(error) => self.message = Some(error),
                }
            }
            Control::Settings => {
                self.keep(cx);
                if let Some(id) = self.task
                    && let Some(card) = self.client.card(id)
                {
                    let options = if card.options == Options::default() {
                        Options::preset()
                    } else {
                        Options::default()
                    };
                    self.message = self.client.settings(id, options).err();
                    self.root.focus(window, cx);
                }
            }
            Control::Prompt | Control::Save | Control::Preview => {
                self.keep(cx);
                if let Some(id) = self.task {
                    if self.needs_save(cx) {
                        self.message = self.client.save_prompt(id).err();
                        self.root.focus(window, cx);
                    } else {
                        self.message = self.client.preview(id).err();
                    }
                } else {
                    self.activate(Control::Create, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn keep(&mut self, cx: &App) {
        if self.editing {
            self.client.save_local(self.task, self.draft(cx));
        }
    }

    fn needs_save(&self, cx: &App) -> bool {
        self.task.is_some_and(|id| {
            self.client.can_edit(id)
                && self.client.card(id).is_some_and(|card| {
                    card.attempts.is_empty() && card.prompt != self.prompt.read(cx).text(cx)
                })
        })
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
                    if this.client.draft(this.task) != Some(&draft) {
                        this.client.save_local(this.task, draft);
                        this.message = None;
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
            source_run: self.source_run,
        }
    }

    fn edit(&mut self, task: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.client.allowed(task) && !task.is_some_and(|id| self.client.can_edit(id)) {
            return;
        }
        self.task = task;
        self.editing = true;
        self.client.plan = None;
        let card = task.and_then(|id| self.client.card(id));
        let draft = self.client.draft(task).cloned().unwrap_or_else(|| Draft {
            title: card.map_or_else(String::new, |card| card.title.clone()),
            prompt: card
                .filter(|card| card.attempts.is_empty())
                .map_or_else(String::new, |card| card.prompt.clone()),
            source_run: card
                .filter(|card| card.section == Section::History)
                .and_then(|card| card.attempts.last())
                .map(|attempt| attempt.run),
        });
        self.source_run = draft.source_run;
        self.title
            .update(cx, |editor, cx| editor.set_text(draft.title, window, cx));
        let hint = match (
            self.source_run,
            card.is_some_and(|card| !card.attempts.is_empty()),
        ) {
            (Some(_), _) => "Retry instructions (optional)",
            (None, true) => "Continuation instructions",
            _ => "Task instructions",
        };
        self.prompt.update(cx, |editor, cx| {
            editor.set_placeholder_text(UiLanguage::label(cx, hint), window, cx);
            editor.set_text(draft.prompt, window, cx);
        });
        let editor = if task.is_none() {
            &self.title
        } else {
            &self.prompt
        };
        editor.focus_handle(cx).focus(window, cx);
        self.route.scroll.set_offset(Default::default());
    }

    fn reset_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = false;
        self.task = None;
        self.source_run = None;
        self.client.plan = None;
        self.message = None;
        // Replacing the editors also discards Undo across project and grant boundaries.
        (self.search, self.title, self.prompt) = Self::editors(window, cx);
        self.root.focus(window, cx);
        self.route.scroll.set_offset(Default::default());
    }

    fn form(&self, route: &mut Route, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let mut form = v_flex().gap_2().child(
            h_flex()
                .justify_between()
                .child(Label::new(label("Local draft")).weight(gpui::FontWeight::SEMIBOLD))
                .child(route.button(
                    Control::Back,
                    Button::new("back", label("Back to tasks")),
                    window,
                    cx,
                )),
        );
        if let Some(id) = self.task {
            let mut title = h_flex()
                .justify_between()
                .child(Label::new(format!("#{id}  {}", self.title.read(cx).text(cx))).truncate());
            if self.client.allowed(Some(id))
                && self
                    .client
                    .card(id)
                    .is_some_and(|card| !card.attempts.is_empty())
            {
                title = title.child(
                    route.button(
                        Control::SwitchStep,
                        Button::new(
                            "switch-step",
                            label(if self.source_run.is_some() {
                                "Continue task"
                            } else {
                                "Retry attempt"
                            }),
                        )
                        .size(ButtonSize::Compact),
                        window,
                        cx,
                    ),
                );
            }
            form = form.child(title);
            if let Some(card) = self.client.card(id)
                && self.source_run.is_some()
            {
                form =
                    form.child(Label::new(label("Source attempt")).color(Color::Muted))
                        .child(h_flex().flex_wrap().children(card.attempts.iter().map(
                            |attempt| {
                                route.button(
                                    Control::Run(attempt.run),
                                    Button::new(
                                        ("run", attempt.run as usize),
                                        format!("#{}", attempt.run),
                                    )
                                    .toggle_state(self.source_run == Some(attempt.run)),
                                    window,
                                    cx,
                                )
                            },
                        )));
            }
        } else {
            form = form.child(route.editor(Control::Title, &self.title, window, cx));
        }
        let card = self.task.and_then(|id| self.client.card(id));
        if card.is_some_and(|card| card.attempts.len() >= 32) {
            form = form.child(Label::new(label(LIMIT)));
        } else {
            form = form.child(route.editor(Control::Prompt, &self.prompt, window, cx));
        }
        if self
            .client
            .project()
            .is_some_and(|project| project.pending.is_some())
        {
            return form
                .child(Label::new(label(
                    self.message.unwrap_or("Response lost. Check operation"),
                )))
                .child(route.button(
                    Control::Reconcile,
                    Button::new("reconcile", label("Check operation")),
                    window,
                    cx,
                ));
        }
        if self
            .task
            .is_some_and(|id| self.client.revision(id) == Err(STALE))
        {
            return form.child(Label::new(label(STALE))).child(route.button(
                Control::Refresh,
                Button::new("refresh", label("Update draft revision")),
                window,
                cx,
            ));
        }
        if let Some(id) = self.task {
            if self.client.can_edit(id)
                && let Some(card) = card
            {
                let preset = card.options == Options::default();
                let settings = if preset {
                    label("Default").to_string()
                } else {
                    format!(
                        "{} · {} · {}",
                        card.options.model, card.options.mode, card.options.effort
                    )
                };
                form = form
                    .child(
                        Label::new(format!("{} · {}", label("Task settings"), settings))
                            .size(LabelSize::Small),
                    )
                    .child(route.button(
                        Control::Settings,
                        Button::new(
                            "settings",
                            label(if preset {
                                "Apply test settings"
                            } else {
                                "Reset task settings"
                            }),
                        ),
                        window,
                        cx,
                    ));
            }
            if self.client.allowed(Some(id)) && card.is_some_and(|card| card.attempts.len() < 32) {
                let (control, title) = if self.needs_save(cx) {
                    (Control::Save, "Save on test client")
                } else {
                    (Control::Preview, "Preview plan")
                };
                form = form.child(route.button(
                    control,
                    Button::new("preview", label(title)).style(ButtonStyle::Filled),
                    window,
                    cx,
                ));
            }
        } else {
            form = form.child(route.button(
                Control::Create,
                Button::new("check", label("Create on test client")).style(ButtonStyle::Filled),
                window,
                cx,
            ));
        }
        if let Some(message) = self.message {
            form = form.child(Label::new(label(message)));
        }
        if let Some(plan) = self
            .task
            .and_then(|id| self.client.current_plan(id))
            .filter(|_| self.client.draft(self.task) == Some(&self.draft(cx)))
        {
            let action = match &plan.request.action {
                Action::Start => label("Start task").to_owned(),
                Action::Retry { run, .. } => format!("{} #{run}", label("Retry attempt")),
                Action::Resume { .. } => label("Continue task").to_owned(),
            };
            form = form.child(
                v_flex()
                    .p_2()
                    .rounded_md()
                    .gap_1()
                    .bg(cx.theme().colors().element_background)
                    .child(Label::new(label("Plan preview")).color(Color::Accent))
                    .child(Label::new(action))
                    .child(Label::new(plan.prompt.clone()))
                    .child(
                        Label::new(format!(
                            "{} {} · {} {}",
                            label("Revision"),
                            plan.request.expected_revision,
                            label("Rules revision"),
                            plan.rules_revision
                        ))
                        .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(format!(
                            "{} · fixture    {} · scripted",
                            label("Task agent"),
                            label("Model")
                        ))
                        .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(format!("{} · offline", label("Rules profile")))
                            .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(format!(
                            "{} · {}",
                            label("Mode"),
                            if plan.options.mode.is_empty() {
                                label("Default")
                            } else {
                                &plan.options.mode
                            }
                        ))
                        .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(format!(
                            "{} · {}",
                            label("Effort"),
                            if plan.options.effort.is_empty() {
                                label("Default")
                            } else {
                                &plan.options.effort
                            }
                        ))
                        .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(plan.preview_id.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            );
            if let Some(reason) = plan.wait_reason {
                let message = if reason == "workspace_busy" {
                    label("Working copy busy")
                } else {
                    label("Waiting for a working copy")
                };
                form = form.child(
                    Label::new(
                        plan.occupied_by
                            .map_or_else(|| message.to_owned(), |id| format!("{message} #{id}")),
                    )
                    .color(Color::Warning),
                );
            } else {
                form = form.child(route.button(
                    Control::Launch,
                    Button::new("launch", label("Run on test client")).style(ButtonStyle::Filled),
                    window,
                    cx,
                ));
            }
        }
        form
    }

    fn contents(&self, route: &mut Route, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let mut body = v_flex()
            .id("test-board")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&route.scroll)
            .px_3()
            .pb_3()
            .gap_2()
            .child(
                Label::new(label("Test client · No data sent"))
                    .color(Color::Warning)
                    .size(LabelSize::Small),
            );
        let access = self.client.access();
        if access != Access::Revoked {
            body = body.child(
                h_flex()
                    .justify_between()
                    .child(route.button(
                        Control::Connection,
                        Button::new(
                            "connection",
                            label(if access == Access::Online {
                                "Disconnect"
                            } else {
                                "Reconnect"
                            }),
                        ),
                        window,
                        cx,
                    ))
                    .child(route.button(
                        Control::Revoke,
                        Button::new("revoke", label("Revoke access")),
                        window,
                        cx,
                    )),
            );
        }
        body = body.child(
            h_flex()
                .gap_1()
                .children(self.client.projects.iter().map(|project| {
                    route.button(
                        Control::Project(project.id),
                        Button::new(project.id, project.path)
                            .toggle_state(project.id == self.client.project_id),
                        window,
                        cx,
                    )
                })),
        );
        if access == Access::Revoked {
            return body
                .child(Label::new(label("Project access revoked")))
                .child(route.button(
                    Control::Grant,
                    Button::new("grant", label("Grant test access")),
                    window,
                    cx,
                ));
        }
        if access == Access::Offline {
            body = body.child(
                Label::new(label("Offline · Draft kept in this window")).color(Color::Muted),
            );
        }
        if self.editing {
            return body.child(self.form(route, window, cx));
        }
        if access != Access::Online {
            return body;
        }
        body = body.child(
            h_flex()
                .gap_1()
                .child(route.editor(Control::Search, &self.search, window, cx))
                .child(route.button(
                    Control::Archive,
                    Button::new("archive", label("Archive")).toggle_state(self.archive),
                    window,
                    cx,
                )),
        );
        if self.client.allowed(None) {
            body = body.child(route.button(
                Control::New,
                Button::new("draft", label("New task")).style(ButtonStyle::Filled),
                window,
                cx,
            ));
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
                let mut attempts = card.attempts.clone();
                attempts.sort_by_key(|attempt| (attempt.step, attempt.run));
                for attempt in &attempts {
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
                if self.client.allowed(Some(id)) || self.client.can_edit(id) {
                    row = row.child(route.button(
                        Control::Card(id),
                        Button::new(("open-draft", id as usize), label("Draft and preview")),
                        window,
                        cx,
                    ));
                }
                body = body.child(row);
            }
        }
        body
    }
}

impl Render for Board {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut route = std::mem::take(&mut self.route);
        route.previous = std::mem::take(&mut route.stops);
        let body = self.contents(&mut route, window, cx).into_any_element();
        route.previous.clear();
        self.route = route;
        body
    }
}
