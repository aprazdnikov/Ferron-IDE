use crate::prelude::*;

pub fn enabled(cx: &App) -> bool {
    matches!(
        cx.theme().name.as_ref(),
        "Ferron Studio Dark" | "Ferron Studio Light"
    )
}

pub fn tab_height(cx: &App) -> Pixels {
    DynamicSpacing::Base32.px(cx) + if enabled(cx) { px(8.) } else { px(0.) }
}

pub fn tab_border(cx: &App) -> gpui::Hsla {
    if enabled(cx) {
        cx.theme().colors().border_variant
    } else {
        cx.theme().colors().border
    }
}

pub fn tab_surface(tab: gpui::Div, selected: bool, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    let tab = tab.rounded(px(5.)).border_1();
    if selected {
        tab.border_color(colors.border)
            .bg(colors.tab_active_background)
    } else {
        tab.border_color(gpui::transparent_black())
            .bg(colors.tab_inactive_background)
            .hover(|style| style.bg(colors.ghost_element_hover))
    }
}
