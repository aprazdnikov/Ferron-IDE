use super::*;
use gpui::{Action, EventEmitter, FocusHandle, Focusable, Pixels};
use workspace::dock::{DockPosition, Panel, PanelEvent};

gpui::actions!(ferron, [ToggleProblems]);
impl EventEmitter<PanelEvent> for ProblemsPanel {}
impl Panel for ProblemsPanel {
    fn persistent_name() -> &'static str {
        "Problems"
    }
    fn panel_key() -> &'static str {
        "FerronProblems"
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
        Some(IconName::Warning)
    }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Problems")
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleProblems)
    }
    fn activation_priority(&self) -> u32 {
        10
    }
}
struct ProblemsPanel {
    focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    view: Option<Entity<ProjectDiagnosticsEditor>>,
}
impl Focusable for ProblemsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
pub fn install(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let handle = cx.weak_entity();
    let panel = cx.new(|cx| ProblemsPanel {
        focus: cx.focus_handle(),
        workspace: handle,
        project: workspace.project().clone(),
        view: None,
    });
    workspace.add_panel(panel, window, cx);
    workspace.register_action(|workspace, _: &ToggleProblems, window, cx| {
        workspace.toggle_panel_focus::<ProblemsPanel>(window, cx);
    });
}
impl Render for ProblemsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self
            .view
            .get_or_insert_with(|| {
                let warnings = cx
                    .try_global::<IncludeWarnings>()
                    .map(|setting| setting.0)
                    .unwrap_or_else(|| {
                        ProjectSettings::get_global(cx).diagnostics.include_warnings
                    });
                let view = cx.new(|cx| {
                    ProjectDiagnosticsEditor::new(
                        warnings,
                        self.project.clone(),
                        self.workspace.clone(),
                        window,
                        cx,
                    )
                });
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                view
            })
            .clone();
        if self.focus.is_focused(window) {
            window.focus(&view.focus_handle(cx), cx);
        }
        let diagnostics = view.read(cx);
        let warnings = view.clone();
        let refresh = view.clone();
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .gap_2()
                    .p_1()
                    .child(Label::new(settings::UiLanguage::label(cx, "Problems")))
                    .child(
                        Label::new(format!(
                            "{}  {}",
                            settings::UiLanguage::label(cx, "Errors"),
                            diagnostics.summary.error_count
                        ))
                        .color(Color::Error),
                    )
                    .child(
                        Button::new(
                            "warnings",
                            format!(
                                "{}  {}",
                                settings::UiLanguage::label(cx, "Warnings"),
                                diagnostics.summary.warning_count
                            ),
                        )
                        .toggle_state(diagnostics.include_warnings)
                        .on_click(move |_, window, cx| {
                            warnings.update(cx, |view, cx| {
                                view.toggle_warnings(&ToggleWarnings, window, cx)
                            })
                        }),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("refresh", settings::UiLanguage::label(cx, "Refresh"))
                            .on_click(move |_, window, cx| {
                                refresh.update(cx, |view, cx| view.refresh(window, cx))
                            }),
                    ),
            )
            .child(div().flex_1().min_h_0().child(view))
    }
}
