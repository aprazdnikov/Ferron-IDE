use super::*;
use settings::UiLanguage;

pub(super) fn title(original: &SharedString, cx: &App) -> SharedString {
    if !ui::studio::enabled(cx) {
        return original.clone();
    }
    let language = UiLanguage::current(cx);
    if let Some((number, noun)) = original.split_once(' ')
        && matches!(noun, "reference" | "references" | "usage" | "usages")
        && let Ok(count) = number.parse::<usize>()
    {
        return language.usage_count(count).into();
    }
    let command = original.trim_start_matches(['▶', '▷', '►', '\u{fe0e}', '\u{fe0f}', ' ']);
    match command {
        "Run Test" | "Run test" => format!("▶ {}", language.translate("Run test")).into(),
        "Run Tests" | "Run tests" => format!("▶ {}", language.translate("Run tests")).into(),
        "Debug Test" | "Debug test" => UiLanguage::label(cx, "Debug test").into(),
        _ => original.clone(),
    }
}

pub(super) fn author(
    editor: &WeakEntity<Editor>,
    position: Anchor,
    cx: &mut App,
) -> Option<AnyElement> {
    let owner = editor.upgrade()?;
    let editor = owner.read(cx);
    if !editor.git_blame_inline_enabled() {
        return None;
    }
    let blame = editor.blame()?.clone();
    let row = {
        let snapshot = editor.buffer().read(cx).read(cx);
        if !position.is_valid(&snapshot) {
            return None;
        }
        let (buffer, point) = snapshot.point_to_buffer_point(position.to_point(&snapshot))?;
        multi_buffer::RowInfo {
            buffer_id: Some(buffer.remote_id()),
            buffer_row: Some(point.row),
            ..Default::default()
        }
    };
    let entry = blame
        .update(cx, |blame, cx| {
            blame.blame_for_rows(&[row], cx).next().flatten()
        })?
        .1;
    let name = entry.author.filter(|name| !name.trim().is_empty())?;
    let weak = owner.downgrade();
    Some(
        h_flex()
            .id("studio-lens-author")
            .gap_1()
            .cursor_pointer()
            .text_color(
                cx.theme()
                    .colors()
                    .editor_code_lens_foreground
                    .unwrap_or(cx.theme().colors().text_muted),
            )
            .hover(|style| style.text_color(cx.theme().colors().text))
            .child(
                Icon::new(IconName::Person)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(util::truncate_and_trailoff(&name, 30))
            .tooltip(ui::Tooltip::text(name))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                if let Some(owner) = weak.upgrade() {
                    owner.update(cx, |editor, cx| {
                        if !position.is_valid(&editor.buffer().read(cx).read(cx)) {
                            return;
                        }
                        editor.change_selections(
                            SelectionEffects::default(),
                            window,
                            cx,
                            |selections| {
                                selections.select_anchor_ranges([position..position]);
                            },
                        );
                        editor.open_git_blame_commit(
                            &crate::actions::OpenGitBlameCommit,
                            window,
                            cx,
                        );
                    });
                }
            })
            .into_any_element(),
    )
}
