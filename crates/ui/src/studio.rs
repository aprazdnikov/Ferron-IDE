use crate::prelude::*;

pub fn enabled(cx: &App) -> bool {
    matches!(
        cx.theme().name.as_ref(),
        "Ferron Studio Dark" | "Ferron Studio Light"
    )
}

pub fn tab_height(cx: &App) -> Pixels {
    let base = DynamicSpacing::Base32.px(cx);
    if enabled(cx) { base + px(12.) } else { base }
}

pub fn tab_label(label: Label, selected: bool, cx: &App) -> Label {
    if !enabled(cx) {
        return label;
    }
    label
        .size(LabelSize::Custom(crate::rems_from_px(15_f32)))
        .when(selected, |label| label.weight(gpui::FontWeight::MEDIUM))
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

pub fn popup<E: gpui::Styled>(element: E, cx: &App) -> E {
    if enabled(cx) {
        element
            .rounded(px(8.))
            .border_color(cx.theme().colors().border)
    } else {
        element
    }
}

pub fn menu_row(item: crate::ListItem, selected: bool, cx: &App) -> crate::ListItem {
    if enabled(cx) {
        item.focused(selected)
    } else {
        item
    }
}

pub fn dialog_bar<E: gpui::Styled>(element: E, cx: &App) -> E {
    if enabled(cx) {
        element
            .px_4()
            .py_2p5()
            .gap_2()
            .bg(cx.theme().colors().surface_background)
    } else {
        element
    }
}
