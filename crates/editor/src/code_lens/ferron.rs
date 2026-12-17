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

pub(super) fn supported(editor: &Editor, cx: &App) -> bool {
    ui::studio::enabled(cx)
        && editor
            .buffer()
            .read(cx)
            .as_singleton()
            .and_then(|buffer| buffer.read(cx).language())
            .is_some_and(|language| {
                matches!(
                    language.name().as_ref(),
                    "Python" | "Go" | "Java" | "Kotlin" | "TypeScript" | "TSX"
                )
            })
}

pub(super) fn declarations(snapshot: language::BufferSnapshot) -> Vec<text::Anchor> {
    snapshot
        .outline(None)
        .items
        .into_iter()
        .filter(|item| {
            item.body_range.is_some()
                || item.text.split_whitespace().any(|word| {
                    matches!(
                        word,
                        "def"
                            | "class"
                            | "func"
                            | "fun"
                            | "function"
                            | "interface"
                            | "type"
                            | "enum"
                    )
                })
                || item.text.contains('(')
        })
        .map(|item| item.selection_range.start)
        .take(200)
        .collect()
}

#[derive(Default)]
pub(super) struct Vision {
    active: Option<Anchor>,
    _request: Option<Task<()>>,
    count: Option<usize>,
}

fn hover(editor: &mut Editor, position: Anchor, hovered: bool, cx: &mut Context<Editor>) {
    let Some(state) = editor.code_lens.as_mut() else {
        return;
    };
    if !hovered {
        if state.vision.active == Some(position) {
            state.vision = Vision::default();
            cx.notify();
        }
        return;
    }
    let Some(project) = editor.project.clone() else {
        return;
    };
    if !position.is_valid(&editor.buffer.read(cx).read(cx)) {
        return;
    }
    let Some((buffer, head)) = editor
        .buffer
        .read(cx)
        .text_anchor_for_position(position, cx)
    else {
        return;
    };
    let version = buffer.read(cx).version();
    state.vision = Vision {
        active: Some(position),
        count: None,
        _request: Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            if buffer.read_with(cx, |buffer, _| buffer.version()) != version {
                return;
            }
            let result = project
                .update(cx, |project, cx| project.references(&buffer, head, cx))
                .await;
            let locations = match result {
                // An unsupported references request can also produce an empty list.
                Ok(Some(locations)) if !locations.is_empty() => locations,
                Ok(_) => return,
                Err(error) => {
                    log::warn!("Code Vision: {error:#}");
                    return;
                }
            };
            owner
                .update(cx, |editor, cx| {
                    let Some(state) = editor.code_lens.as_mut() else {
                        return;
                    };
                    if state.vision.active != Some(position) || buffer.read(cx).version() != version
                    {
                        return;
                    }
                    let snapshot = buffer.read(cx).snapshot();
                    let offset = head.to_offset(&snapshot);
                    state.vision.count = Some(
                        locations
                            .iter()
                            .filter(|location| {
                                location.buffer != buffer
                                    || !(location.range.start.to_offset(&snapshot)
                                        ..location.range.end.to_offset(&snapshot))
                                        .contains(&offset)
                            })
                            .count(),
                    );
                    cx.notify();
                })
                .ok();
        })),
    };
}

pub(super) fn links(owner: &WeakEntity<Editor>, position: Anchor, cx: &App) -> Vec<AnyElement> {
    let Some(entity) = owner.upgrade() else {
        return Vec::new();
    };
    let editor = entity.read(cx);
    let Some(state) = editor.code_lens.as_ref() else {
        return Vec::new();
    };
    let snapshot = editor.buffer().read(cx).read(cx);
    if !position.is_valid(&snapshot) {
        return Vec::new();
    }
    let runnable = snapshot
        .point_to_buffer_point(position.to_point(&snapshot))
        .is_some_and(|(buffer, point)| {
            editor
                .runnables
                .runnables((buffer.remote_id(), point.row))
                .is_some()
        });
    let count = state
        .vision
        .count
        .filter(|_| state.vision.active == Some(position));
    let title = count
        .map(|count| UiLanguage::current(cx).usage_count(count))
        .unwrap_or_else(|| UiLanguage::label(cx, "Usages").to_string());
    let mut links = Vec::new();
    let launch = runnable.then(|| ("vision-run", format!("▶ {}", UiLanguage::label(cx, "Run…"))));
    for (id, label) in std::iter::once(("vision-usages", title)).chain(launch) {
        let run = id == "vision-run";
        let weak = owner.clone();
        let pointer = owner.clone();
        links.push(
            div()
                .id(id)
                .cursor_pointer()
                .text_color(
                    cx.theme()
                        .colors()
                        .editor_code_lens_foreground
                        .unwrap_or(cx.theme().colors().text_muted),
                )
                .hover(|style| style.text_color(cx.theme().colors().text))
                .child(label)
                .when(!run, |link| {
                    link.on_hover(move |hovered, _, cx| {
                        if let Some(owner) = pointer.upgrade() {
                            owner.update(cx, |editor, cx| hover(editor, position, *hovered, cx));
                        }
                    })
                })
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
                            if run {
                                editor.run_from_code(window, cx);
                            } else if let Some(task) = editor.find_all_references(
                                &crate::actions::FindAllReferences::default(),
                                window,
                                cx,
                            ) {
                                task.detach_and_log_err(cx);
                            }
                        });
                    }
                })
                .into_any_element(),
        );
    }
    links
}
