use crate::{Editor, SelectionEffects, actions::ToggleCodeActions, hover_popover::hide_hover};
use gpui::{AnyElement, Context};
use lsp::DiagnosticSeverity;
use multi_buffer::Anchor;
use settings::UiLanguage;
use ui::prelude::*;

pub(super) fn header(severity: DiagnosticSeverity, cx: &Context<Editor>) -> AnyElement {
    let (label, icon, color) = match severity {
        DiagnosticSeverity::ERROR => ("Error", IconName::XCircle, Color::Error),
        DiagnosticSeverity::WARNING => ("Warning", IconName::Warning, Color::Warning),
        DiagnosticSeverity::HINT => ("Hint", IconName::Info, Color::Hint),
        _ => ("Information", IconName::Info, Color::Info),
    };
    h_flex()
        .gap_1()
        .pb_1()
        .child(Icon::new(icon).size(IconSize::Small).color(color))
        .child(
            Label::new(UiLanguage::label(cx, label))
                .size(LabelSize::Small)
                .weight(gpui::FontWeight::MEDIUM)
                .color(color),
        )
        .into_any_element()
}

pub(super) fn actions(position: Anchor, cx: &mut Context<Editor>) -> AnyElement {
    h_flex()
        .pt_1()
        .mt_1()
        .border_t_1()
        .border_color(cx.theme().colors().border_variant)
        .child(
            Button::new(
                "diagnostic-actions",
                UiLanguage::label(cx, "Show Code Actions"),
            )
            .label_size(LabelSize::Small)
            .color(Color::Accent)
            .on_click(cx.listener(move |editor, _, window, cx| {
                hide_hover(editor, cx);
                if !position.is_valid(&editor.buffer().read(cx).read(cx)) {
                    return;
                }
                editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                    selections.select_anchor_ranges([position..position]);
                });
                editor.show_diagnostic_actions(window, cx);
            })),
        )
        .into_any_element()
}

impl Editor {
    pub(super) fn inspection_profile_changed(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if !self.diagnostics_enabled() {
            return;
        }
        if self.hover_state.diagnostic_popover.is_some() {
            hide_hover(self, cx);
        }
        self.dismiss_diagnostics(cx);
        self.scrollbar_marker_state.pending_refresh = None;
        self.scrollbar_marker_state.dirty = true;
        self.refresh_inline_diagnostics(false, window, cx);
        cx.notify();
    }

    pub fn show_diagnostic_actions(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.refresh_code_actions_for_selection(window, cx);
        self.toggle_code_actions(&ToggleCodeActions::default(), window, cx);
    }
}
