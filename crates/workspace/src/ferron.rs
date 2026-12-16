use crate::dock::PanelButtons;
use gpui::{App, Entity};
use ui::{IconButton, Tooltip, prelude::*};

gpui::actions!(ferron, [SearchEverywhere]);

pub const SEARCH_EVERYWHERE: &str = "Search Everywhere";
pub const GO_TO_FILE: &str = "Go to File...";
pub const GO_TO_SYMBOL: &str = "Go to Symbol in Project";
pub const SPAWN_TASK: &str = "Spawn Task";
pub const START_DEBUGGER: &str = "Start Debugger";

pub(super) struct Studio {
    pub left: Entity<PanelButtons>,
    pub bottom: Entity<PanelButtons>,
    pub right: Entity<PanelButtons>,
}

pub fn command(
    name: &'static str,
    title: &'static str,
    icon: IconName,
    color: Color,
    cx: &App,
) -> Option<IconButton> {
    // Panels and task providers are registered by the application, outside workspace.
    let title = settings::UiLanguage::label(cx, title);
    let action = cx.build_action(name, None).ok()?;
    Some(
        IconButton::new(name, icon)
            .size(ButtonSize::Large)
            .icon_color(color)
            .aria_label(title)
            .tooltip(Tooltip::for_action_title(title, action.as_ref()))
            .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx)),
    )
}

pub struct RunControls(pub fn(&crate::Workspace, &mut App) -> gpui::AnyView);

impl gpui::Global for RunControls {}

pub fn toolbar(controls: Option<gpui::AnyView>, cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .gap_0p5()
        .children(controls)
        .children(command(
            "task::Rerun",
            "Rerun task",
            IconName::Rerun,
            Color::Default,
            cx,
        ))
        .children(command(
            "debugger::Stop",
            "Stop debugging",
            IconName::Stop,
            Color::Error,
            cx,
        ))
        .children(command(
            "ferron::SearchEverywhere",
            SEARCH_EVERYWHERE,
            IconName::MagnifyingGlass,
            Color::Default,
            cx,
        ))
}

impl Studio {
    pub(super) fn frame<T: IntoElement>(&self, content: T, cx: &App) -> impl IntoElement + use<T> {
        let colors = cx.theme().colors();
        let rail = || {
            v_flex()
                .flex_none()
                .items_center()
                .w_10()
                .h_full()
                .py_1()
                .gap_1()
                .bg(colors.panel_background)
                .border_color(colors.border)
        };
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                rail()
                    .id("ferron-left")
                    .overflow_y_scroll()
                    .border_r_1()
                    .child(self.left.clone())
                    .child(div().flex_1())
                    .child(self.bottom.clone()),
            )
            .child(content)
            .child(
                rail()
                    .id("ferron-right")
                    .overflow_y_scroll()
                    .border_l_1()
                    .children(command(
                        "file_finder::Toggle",
                        GO_TO_FILE,
                        IconName::MagnifyingGlass,
                        Color::Default,
                        cx,
                    ))
                    .children(command(
                        "project_symbols::Toggle",
                        GO_TO_SYMBOL,
                        IconName::Code,
                        Color::Default,
                        cx,
                    ))
                    .child(self.right.clone()),
            )
    }
}
