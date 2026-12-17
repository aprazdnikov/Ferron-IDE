use crate::{
    Editor,
    actions::{NextMethod, PreviousMethod},
};
use gpui::{Context, TaskExt, Window};
use language::{BufferSnapshot, OutlineItem};

impl Editor {
    pub(super) fn next_method(
        &mut self,
        _: &NextMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_outline_by_offset(window, cx, 1, true)
            .detach_and_log_err(cx);
    }

    pub(super) fn previous_method(
        &mut self,
        _: &PreviousMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_outline_by_offset(window, cx, -1, true)
            .detach_and_log_err(cx);
    }
}

pub(super) fn is_callable(item: &OutlineItem<text::Anchor>, buffer: &BufferSnapshot) -> bool {
    let words = item.text.split_whitespace();
    for word in words {
        match word {
            "class" | "interface" | "enum" | "struct" | "trait" | "object" | "type" => {
                return false;
            }
            "def" | "fn" | "fun" | "function" | "func" => return true,
            _ => {}
        }
    }
    // Some document symbol providers return only the name in the outline.
    item.text.contains('(')
        || buffer
            .chars_at(item.selection_range.end)
            .take(32)
            .find(|ch| !matches!(ch, ' ' | '\t'))
            == Some('(')
}
