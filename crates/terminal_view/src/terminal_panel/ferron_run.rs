use super::*;
use gpui::{Action, EventEmitter, FocusHandle, Focusable, Pixels};
use workspace::dock::{DockPosition, Panel, PanelEvent};

gpui::actions!(ferron, [ToggleRun]);
impl EventEmitter<PanelEvent> for RunPanel {}
impl Panel for RunPanel {
    fn persistent_name() -> &'static str {
        "Run"
    }
    fn panel_key() -> &'static str {
        "FerronRun"
    }
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }
    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Bottom)
    }
    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}
    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(300.)
    }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::PlayFilled)
    }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Run")
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleRun)
    }
    fn activation_priority(&self) -> u32 {
        9
    }
    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        self.panel.read(cx).activation_focus_handle(cx)
    }
    fn is_zoomed(&self, window: &Window, cx: &App) -> bool {
        self.panel.read(cx).is_zoomed(window, cx)
    }
    fn set_zoomed(&mut self, zoomed: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.panel
            .update(cx, |panel, cx| panel.set_zoomed(zoomed, window, cx))
    }
}
impl Focusable for RunPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.panel.focus_handle(cx)
    }
}
pub(super) fn reveal(
    run: bool,
    focus: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match (run, focus) {
        (true, true) => {
            workspace.focus_panel::<RunPanel>(window, cx);
        }
        (true, false) => {
            workspace.open_panel::<RunPanel>(window, cx);
        }
        (false, true) => {
            workspace.focus_panel::<TerminalPanel>(window, cx);
        }
        (false, false) => {
            workspace.open_panel::<TerminalPanel>(window, cx);
        }
    }
}
pub(super) fn install(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<RunPanel> {
    let panel = cx.new(|cx| {
        let mut panel = TerminalPanel::new(workspace, window, cx);
        panel.is_run = true;
        panel.active_pane.update(cx, |pane, cx| {
            pane.set_render_tab_bar_buttons(cx, |_, _, _| (None, None))
        });
        panel
    });
    let run = cx.new(|cx: &mut Context<RunPanel>| {
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&panel, |_, _, event: &PanelEvent, cx| {
            cx.emit(match event {
                PanelEvent::Close => PanelEvent::Close,
                PanelEvent::ZoomIn => PanelEvent::ZoomIn,
                PanelEvent::ZoomOut => PanelEvent::ZoomOut,
                PanelEvent::Activate => PanelEvent::Activate,
            })
        })
        .detach();
        RunPanel {
            panel,
            history: Default::default(),
            show_history: false,
        }
    });
    workspace.add_panel(run.clone(), window, cx);
    workspace.register_action(|workspace, _: &ToggleRun, window, cx| {
        workspace.toggle_panel_focus::<RunPanel>(window, cx);
    });
    run
}
struct Execution {
    terminal: gpui::EntityId,
    label: String,
    started: std::time::Instant,
    result: Option<(std::time::Duration, Option<ExitStatus>)>,
}
impl Execution {
    fn status(&self, cx: &App) -> String {
        match self.result {
            None => settings::UiLanguage::label(cx, "Running").into(),
            Some((duration, status)) => {
                let result = status
                    .and_then(|status| status.code())
                    .map(|code| {
                        settings::UiLanguage::label(cx, "Exit code {code}")
                            .replace("{code}", &code.to_string())
                    })
                    .unwrap_or_else(|| settings::UiLanguage::label(cx, "Terminated").into());
                settings::UiLanguage::label(cx, "{result}  ·  {seconds}s")
                    .replace("{result}", &result)
                    .replace("{seconds}", &format!("{:.2}", duration.as_secs_f32()))
            }
        }
    }
}
pub(super) struct RunPanel {
    pub(super) panel: Entity<TerminalPanel>,
    history: std::collections::VecDeque<Execution>,
    show_history: bool,
}
impl RunPanel {
    pub(super) fn started(
        &mut self,
        terminal: gpui::EntityId,
        task: &SpawnInTerminal,
        cx: &mut Context<Self>,
    ) {
        self.history.push_front(Execution {
            terminal,
            label: task.label.clone(),
            started: std::time::Instant::now(),
            result: None,
        });
        self.show_history = false;
        cx.notify()
    }
    pub(super) fn finished(
        &mut self,
        terminal: gpui::EntityId,
        status: Option<ExitStatus>,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self
            .history
            .iter_mut()
            .find(|entry| entry.terminal == terminal)
        {
            entry.result = Some((entry.started.elapsed(), status));
        }
        let mut completed = 0;
        self.history.retain(|entry| {
            if entry.result.is_none() {
                return true;
            }
            completed += 1;
            completed <= 20
        });
        cx.notify()
    }
}
impl Render for RunPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = self.panel.read(cx).active_pane.clone();
        let active = pane
            .read(cx)
            .active_item()
            .and_then(|item| item.downcast::<TerminalView>())
            .map(|view| view.read(cx).terminal().clone());
        let mut bar = h_flex()
            .p_1()
            .gap_2()
            .child(Label::new(settings::UiLanguage::label(cx, "Run")));
        if self.panel.read(cx).has_no_terminals(cx) {
            bar = bar.child(
                Label::new(settings::UiLanguage::label(
                    cx,
                    "Choose a configuration in the title bar to start a task",
                ))
                .color(Color::Muted),
            );
        }
        if let Some(terminal) = active
            && let Some(task) = terminal.read(cx).task()
        {
            let entry = self
                .history
                .iter()
                .find(|entry| entry.terminal == terminal.entity_id());
            let id = task.spawned_task.id.clone();
            bar = bar
                .child(if task.status == terminal::TaskStatus::Running {
                    Button::new("stop", settings::UiLanguage::label(cx, "Stop"))
                        .color(Color::Error)
                        .on_click(move |_, _, cx| {
                            terminal.update(cx, |terminal, _| terminal.kill_active_task())
                        })
                } else {
                    Button::new("rerun", settings::UiLanguage::label(cx, "Rerun")).on_click(
                        move |_, window, cx| {
                            window
                                .dispatch_action(Box::new(crate::terminal_rerun_override(&id)), cx)
                        },
                    )
                })
                .when_some(entry, |bar, entry| {
                    let color = match entry.result {
                        None => Color::Accent,
                        Some((_, Some(status))) if status.success() => Color::Success,
                        Some(_) => Color::Error,
                    };
                    bar.child(Label::new(entry.status(cx)).color(color)).child(
                        div().min_w_0().flex_1().child(
                            Label::new(entry.label.clone())
                                .truncate()
                                .color(Color::Muted),
                        ),
                    )
                });
        }
        v_flex()
            .size_full()
            .child(
                bar.child(div().flex_1()).child(
                    Button::new(
                        "history",
                        if self.show_history {
                            settings::UiLanguage::label(cx, "Console")
                        } else {
                            settings::UiLanguage::label(cx, "History")
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_history = !this.show_history;
                        cx.notify()
                    })),
                ),
            )
            .child(div().flex_1().min_h_0().child(self.panel.clone()))
            .when(self.show_history, |this| {
                this.child(
                    v_flex()
                        .id("runs")
                        .max_h(px(150.))
                        .overflow_y_scroll()
                        .px_2()
                        .children(self.history.iter().map(|entry| {
                            h_flex()
                                .gap_2()
                                .child(Label::new(entry.status(cx)).color(Color::Muted))
                                .child(Label::new(entry.label.clone()).truncate())
                        })),
                )
            })
    }
}
