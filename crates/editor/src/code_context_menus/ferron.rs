use super::*;

pub(super) fn signature<'a>(label: &str, detail: Option<&'a str>) -> Option<&'a str> {
    let detail = detail?.trim();
    if !detail.starts_with('(') || label.contains('(') || detail.contains(['\n', '\r']) {
        return None;
    }
    Some(detail)
}

pub(super) fn details(completion: &Completion, main: &str, suffix: &str) -> (String, String) {
    let mut name = main.to_owned();
    let mut result = suffix.to_owned();
    if let Some(item) = completion.source.lsp_completion(false) {
        let details = item.label_details.as_ref();
        if let Some(parameters) =
            signature(main, details.and_then(|details| details.detail.as_deref()))
        {
            name.push_str(parameters);
        }
        // Some language adapters leave the LSP detail out of the highlighted label.
        if result.is_empty()
            && let Some(detail) = details
                .and_then(|details| details.description.as_deref())
                .into_iter()
                .chain(item.detail.as_deref())
                .map(str::trim)
                .find(|text| {
                    !text.is_empty()
                        && !text.contains(['\n', '\r'])
                        && *text != name
                        && *text != main
                })
        {
            append_detail(&mut name, &mut result, detail);
        }
    }
    (name, result)
}

fn append_detail(name: &mut String, result: &mut String, detail: &str) {
    let end = label_end(detail, 0);
    if end > 0 && !name.contains('(') {
        name.push_str(&detail[..end]);
    }
    result.push_str(detail[end..].trim());
}

pub(super) fn label_end(text: &str, end: usize) -> usize {
    let Some(suffix) = text.get(end..) else {
        return end;
    };
    let trimmed = suffix.trim_start();
    if !trimmed.starts_with('(') {
        return end;
    }
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (offset, ch) in trimmed.char_indices() {
        if let Some(delimiter) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == delimiter {
                quote = None;
            }
            continue;
        }
        if matches!(ch, '"' | '`') {
            quote = Some(ch);
            continue;
        }
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return text.len() - trimmed.len() + offset + 1;
                }
            }
            _ => {}
        }
    }
    end
}

pub(super) fn badge(
    kind: CompletionItemKind,
    letter: &'static str,
    color: Option<gpui::Hsla>,
    item_ix: usize,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let tint = match kind {
        CompletionItemKind::CLASS | CompletionItemKind::STRUCT | CompletionItemKind::INTERFACE => {
            cx.theme().status().created
        }
        CompletionItemKind::FIELD | CompletionItemKind::PROPERTY => cx.theme().status().warning,
        CompletionItemKind::VARIABLE => cx.theme().status().modified,
        _ => color.unwrap_or(colors.text_accent),
    };
    div()
        .id(("completion-kind", item_ix))
        .flex_none()
        .size(rems_from_px(16_f32))
        .line_height(rems_from_px(16_f32))
        .text_size(rems_from_px(11_f32))
        .font_weight(FontWeight::BOLD)
        .text_center()
        .rounded_full()
        .bg(tint.opacity(0.17))
        .text_color(tint)
        .tooltip(Tooltip::text(settings::UiLanguage::label(
            cx,
            completion_kind_name(kind),
        )))
        .child(letter.to_ascii_uppercase())
        .into_any_element()
}

pub(super) fn documentation(
    body: Div,
    completion: &Completion,
    max_width: Pixels,
    cx: &App,
) -> Div {
    let label = &completion.label;
    let (main, suffix) = label
        .text
        .split_at(label_end(&label.text, label.filter_range.end));
    let (mut title, detail) = details(completion, main, suffix);
    if !detail.trim().is_empty() {
        if title.ends_with(')')
            && !["->", "→", ":"]
                .iter()
                .any(|prefix| detail.trim_start().starts_with(*prefix))
        {
            title.push_str(" · ");
        } else {
            title.push(' ');
        }
        title.push_str(detail.trim());
    }
    v_flex()
        .max_w(max_width.min(px(420.)))
        .child(
            div()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(title).weight(FontWeight::MEDIUM).truncate()),
        )
        .child(body.py_1().text_ui_sm(cx))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_return_type_without_repeating_parameters() {
        for label in ["calculate", "calculate(x: int)"] {
            let mut name = label.to_owned();
            let mut result = String::new();
            append_detail(&mut name, &mut result, "(x: int) -> int");
            assert_eq!(name, "calculate(x: int)");
            assert_eq!(result, "-> int");
        }
    }

    #[test]
    fn signatures_preserve_unicode_and_nested_parameters() {
        let name = "сумма";
        for suffix in ["(x: int)", " (f: (x: T) => U)"] {
            let text = format!("{name}{suffix} -> int");
            assert_eq!(label_end(&text, name.len()), name.len() + suffix.len());
        }
        for suffix in [r#"(x = ")")"#, r#"(x = "\"(")"#, "(x: &'a str)"] {
            let text = format!("foo{suffix} -> int");
            assert_eq!(label_end(&text, 3), 3 + suffix.len());
        }
        assert_eq!(label_end("foo (x", 3), 3);
        assert_eq!(label_end("foo int", 3), 3);
        assert_eq!(signature("foo int", Some("(x: int)")), Some("(x: int)"));
        assert_eq!(signature("foo(x: int)", Some("(x: int)")), None);
        assert_eq!(signature("foo", Some("module")), None);
    }
}
