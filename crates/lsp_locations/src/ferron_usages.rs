use super::*;
use gpui::{Action, EventEmitter, FocusHandle, Focusable, Pixels};
use picker::{MatchLocation, PreviewBackend, PreviewLayout, PreviewUpdate};
use settings::UiLanguage;
use workspace::dock::{DockPosition, Panel, PanelEvent};

gpui::actions!(ferron, [ToggleUsages]);
impl EventEmitter<PanelEvent> for UsagesPanel {}
impl Panel for UsagesPanel {
    fn persistent_name() -> &'static str {
        "Usages"
    }
    fn panel_key() -> &'static str {
        "FerronUsages"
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
        Some(IconName::MagnifyingGlass)
    }
    fn icon_tooltip(&self, _: &Window, cx: &App) -> Option<&'static str> {
        Some(UiLanguage::label(cx, "Usages"))
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleUsages)
    }
    fn activation_priority(&self) -> u32 {
        12
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Access {
    Read,
    Write,
    #[default]
    Unknown,
}

struct Usage {
    location: LocationMatch,
    class: Option<String>,
    access: Access,
}

struct Search {
    symbol: String,
    usages: Vec<Usage>,
}

enum Row {
    File(String),
    Class(String),
    Usage(usize),
}

struct UsagesPanel {
    workspace: WeakEntity<Workspace>,
    focus: FocusHandle,
    preview: Arc<dyn PreviewBackend>,
    scroll: gpui::UniformListScrollHandle,
    history: Vec<Search>,
    current: usize,
    rows: Vec<Row>,
    selected: Option<usize>,
    group_classes: bool,
    filter: Option<Access>,
    pending: Option<Task<()>>,
    loading: bool,
}

impl Focusable for UsagesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub(super) fn search(editor: &WeakEntity<Editor>, window: &mut Window, cx: &mut App) -> bool {
    let Some(workspace) = editor
        .upgrade()
        .and_then(|editor| editor.read(cx).workspace())
    else {
        return false;
    };
    workspace.update(cx, |workspace, cx| {
        let project = workspace.project().clone();
        let owner = cx.weak_entity();
        let panel = workspace.panel::<UsagesPanel>(cx).unwrap_or_else(|| {
            let preview = picker_preview::editor_preview(project.clone(), window, cx);
            let panel = cx.new(|cx| UsagesPanel {
                workspace: owner.clone(),
                focus: cx.focus_handle(),
                preview,
                scroll: Default::default(),
                history: Vec::new(),
                current: 0,
                rows: Vec::new(),
                selected: None,
                group_classes: true,
                filter: None,
                pending: None,
                loading: false,
            });
            workspace.add_panel(panel.clone(), window, cx);
            workspace.register_action(|workspace, _: &ToggleUsages, window, cx| {
                workspace.toggle_panel_focus::<UsagesPanel>(window, cx);
            });
            panel
        });
        let editor = editor.clone();
        panel.update(cx, |panel, cx| {
            panel.loading = true;
            cx.notify();
            panel.pending = Some(cx.spawn_in(window, async move |panel, cx| {
                load(panel, editor, owner, project, cx).await;
            }));
        });
    });
    true
}

async fn load(
    panel: WeakEntity<UsagesPanel>,
    editor: WeakEntity<Editor>,
    owner: WeakEntity<Workspace>,
    project: Entity<Project>,
    cx: &mut AsyncWindowContext,
) {
    let matches =
        run_picker_matches(LspPickerKind::References, &editor, &owner, &project, cx).await;
    let empty = matches.as_ref().is_some_and(Vec::is_empty);
    let Some(matches) = matches.filter(|matches| !matches.is_empty()) else {
        panel
            .update(cx, |panel, cx| {
                panel.loading = false;
                cx.notify()
            })
            .log_err();
        if empty {
            show_no_results_toast(&owner, LspPickerKind::References, cx);
        }
        return;
    };
    let symbol = matches
        .first()
        .and_then(|location| location.display_text.get(location.match_range.clone()))
        .unwrap_or_default()
        .to_string();
    let mut files = Vec::new();
    let mut snapshots = HashMap::default();
    for group in matches.chunk_by(|a, b| a.path == b.path) {
        if let Some(first) = group.first() {
            files.push((first.buffer.clone(), first.anchor_range.start, group.len()));
            snapshots.insert(
                first.buffer.entity_id(),
                first.buffer.read_with(cx, |buffer, _| buffer.snapshot()),
            );
        }
    }
    let usages = cx
        .background_spawn(async move {
            matches
                .into_iter()
                .map(|location| {
                    let class = snapshots
                        .get(&location.buffer.entity_id())
                        .and_then(|snapshot| {
                            let names = snapshot
                                .outline_items_as_offsets_containing(
                                    location.range.clone(),
                                    false,
                                    None,
                                )
                                .into_iter()
                                .filter(|item| is_class(&item.text))
                                .map(|item| item.text.to_string())
                                .collect::<Vec<_>>();
                            (!names.is_empty()).then(|| names.join(" › "))
                        });
                    Usage {
                        location,
                        class,
                        access: Access::Unknown,
                    }
                })
                .collect()
        })
        .await;
    if panel
        .update_in(cx, |panel, window, cx| {
            panel.history.push(Search { symbol, usages });
            if panel.history.len() > 8 {
                panel.history.remove(0);
            }
            panel.current = panel.history.len().saturating_sub(1);
            panel.filter = None;
            panel.rebuild(false, window, cx);
        })
        .is_err()
    {
        return;
    }
    owner
        .update_in(cx, |workspace, window, cx| {
            workspace.focus_panel::<UsagesPanel>(window, cx);
        })
        .log_err();
    classify(&panel, project, files, cx).await;
    panel
        .update_in(cx, |panel, window, cx| {
            panel.loading = false;
            panel.rebuild(true, window, cx);
        })
        .log_err();
}

async fn classify(
    panel: &WeakEntity<UsagesPanel>,
    project: Entity<Project>,
    files: Vec<(Entity<Buffer>, Anchor, usize)>,
    cx: &mut AsyncWindowContext,
) {
    let mut offset = 0;
    for (buffer, anchor, count) in files {
        let highlights = project
            .update(cx, |project, cx| {
                project.document_highlights(&buffer, anchor, cx)
            })
            .await
            .log_err()
            .unwrap_or_default();
        let access = buffer.read_with(cx, |buffer, _| {
            let snapshot = buffer.snapshot();
            highlights
                .into_iter()
                .map(|highlight| {
                    let start: usize = snapshot.summary_for_anchor(&highlight.range.start);
                    let end: usize = snapshot.summary_for_anchor(&highlight.range.end);
                    let access = match highlight.kind {
                        lsp::DocumentHighlightKind::WRITE => Access::Write,
                        lsp::DocumentHighlightKind::READ => Access::Read,
                        _ => Access::Unknown,
                    };
                    ((start, end), access)
                })
                .collect::<HashMap<_, _>>()
        });
        if panel
            .update(cx, |panel, cx| {
                if let Some(group) = panel
                    .history
                    .last_mut()
                    .and_then(|search| search.usages.get_mut(offset..offset + count))
                {
                    let snapshot = buffer.read(cx).snapshot();
                    for usage in group {
                        let range = &usage.location.anchor_range;
                        usage.access = access
                            .get(&(
                                snapshot.summary_for_anchor(&range.start),
                                snapshot.summary_for_anchor(&range.end),
                            ))
                            .copied()
                            .unwrap_or_default();
                    }
                }
            })
            .is_err()
        {
            return;
        }
        offset += count;
    }
}

fn is_class(title: &str) -> bool {
    title
        .split(|character: char| character.is_whitespace() || character == '<')
        .any(|token| {
            matches!(
                token,
                "class" | "struct" | "impl" | "interface" | "enum" | "trait" | "object" | "record"
            )
        })
}

impl UsagesPanel {
    fn usage(&self, row: usize) -> Option<&Usage> {
        let Row::Usage(index) = self.rows.get(row)? else {
            return None;
        };
        self.history.get(self.current)?.usages.get(*index)
    }

    fn rebuild(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.selected.and_then(|row| match self.rows.get(row) {
            Some(Row::Usage(index)) if keep => Some(*index),
            _ => None,
        });
        self.rows.clear();
        let mut selected = None;
        let mut file = None;
        let mut class = None;
        if let Some(search) = self.history.get(self.current) {
            for (index, usage) in search.usages.iter().enumerate() {
                if self.filter.is_some_and(|filter| filter != usage.access) {
                    continue;
                }
                let path = &usage.location.path;
                if file != Some(path) {
                    let name = self
                        .workspace
                        .upgrade()
                        .and_then(|workspace| {
                            workspace
                                .read(cx)
                                .project()
                                .read(cx)
                                .short_full_path_for_project_path(path, cx)
                        })
                        .unwrap_or_else(|| path.path.as_unix_str().to_string());
                    self.rows.push(Row::File(name));
                    file = Some(path);
                    class = None;
                }
                if self.group_classes && class != usage.class.as_ref() {
                    class = usage.class.as_ref();
                    if let Some(class) = class {
                        self.rows.push(Row::Class(class.clone()));
                    }
                }
                if selected.is_none() || previous == Some(index) {
                    selected = Some(self.rows.len());
                }
                self.rows.push(Row::Usage(index));
            }
        }
        self.selected = None;
        if let Some(row) = selected {
            self.select(row, window, cx);
        } else {
            self.preview.clear(cx);
            cx.notify();
        }
    }

    fn select(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(usage) = self.usage(row) else { return };
        let location = &usage.location;
        let snapshot = location.buffer.read(cx).snapshot();
        let range = snapshot.summary_for_anchor(&location.anchor_range.start)
            ..snapshot.summary_for_anchor(&location.anchor_range.end);
        self.preview.update(
            PreviewUpdate::from_buffer(
                location.buffer.clone(),
                MatchLocation {
                    anchor_range: location.anchor_range.clone(),
                    range,
                },
            ),
            window,
            cx,
        );
        self.selected = Some(row);
        self.scroll
            .scroll_to_item(row, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    fn jump(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(usage) = self.selected.and_then(|row| self.usage(row)) else {
            return;
        };
        let location = &usage.location;
        let buffer = location.buffer.clone();
        let anchor = location.anchor_range.start;
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let point = buffer.read(cx).snapshot().summary_for_anchor(&anchor);
                    let editor = workspace.open_project_item::<Editor>(
                        None, buffer, true, true, false, false, window, cx,
                    );
                    editor.update(cx, |editor, cx| {
                        editor.go_to_singleton_buffer_point(point, window, cx)
                    });
                })
                .log_err();
        });
    }
}

impl Render for UsagesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let colors = cx.theme().colors();
        let search = self.history.get(self.current);
        let mut toolbar = h_flex()
            .h(px(34.))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(Label::new(label("Usages")).weight(gpui::FontWeight::MEDIUM))
            .child(
                Label::new(
                    search
                        .map(|search| search.symbol.clone())
                        .unwrap_or_default(),
                )
                .color(Color::Accent)
                .truncate(),
            );
        for (prev, icon, title) in [
            (true, IconName::ChevronLeft, "Previous search"),
            (false, IconName::ChevronRight, "Next search"),
        ] {
            toolbar = toolbar.child(
                IconButton::new(title, icon)
                    .disabled(if prev {
                        self.current == 0
                    } else {
                        self.current + 1 >= self.history.len()
                    })
                    .tooltip(ui::Tooltip::text(label(title)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let index = if prev {
                            this.current.saturating_sub(1)
                        } else {
                            this.current + 1
                        };
                        if index < this.history.len() {
                            this.current = index;
                            this.filter = None;
                            this.rebuild(false, window, cx);
                        }
                    })),
            );
        }
        toolbar = toolbar.child(
            Label::new(format!(
                "{}/{}",
                self.current + usize::from(search.is_some()),
                self.history.len()
            ))
            .size(LabelSize::Small)
            .color(Color::Muted),
        );
        for (filter, title) in [
            (None, "All"),
            (Some(Access::Read), "Reads"),
            (Some(Access::Write), "Writes"),
            (Some(Access::Unknown), "Unclassified"),
        ] {
            let count = search.map_or(0, |search| {
                search
                    .usages
                    .iter()
                    .filter(|usage| filter.is_none_or(|filter| usage.access == filter))
                    .count()
            });
            toolbar = toolbar.child(
                Button::new(title, format!("{}  {count}", label(title)))
                    .toggle_state(self.filter == filter)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.filter = filter;
                        this.rebuild(true, window, cx);
                        window.focus(&this.focus, cx);
                    })),
            );
        }
        toolbar = toolbar
            .child(div().flex_1())
            .when(self.loading, |bar| {
                bar.child(
                    Label::new(label("Finding usages…"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .child(
                Button::new("classes", label("Group by class"))
                    .toggle_state(self.group_classes)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.group_classes = !this.group_classes;
                        this.rebuild(true, window, cx);
                    })),
            )
            .child(
                IconButton::new("clear", IconName::Trash)
                    .tooltip(ui::Tooltip::text(label("Clear usage history")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pending = None;
                        this.loading = false;
                        this.history.clear();
                        this.current = 0;
                        this.filter = None;
                        this.rebuild(false, window, cx);
                    })),
            );
        let list = gpui::uniform_list(
            "usage-list",
            self.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        let colors = cx.theme().colors();
                        let row = h_flex()
                            .w_full()
                            .h(px(25.))
                            .px_2()
                            .gap_2()
                            .overflow_hidden();
                        Some(match this.rows.get(index)? {
                            Row::File(path) => row
                                .child(
                                    Icon::new(IconName::File)
                                        .size(IconSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(Label::new(path.clone()).truncate_start())
                                .into_any_element(),
                            Row::Class(class) => row
                                .pl_5()
                                .child(
                                    Label::new(class.clone())
                                        .color(Color::Accent)
                                        .size(LabelSize::Small)
                                        .truncate(),
                                )
                                .into_any_element(),
                            Row::Usage(_) => {
                                let usage = this.usage(index)?;
                                let location = &usage.location;
                                let (mark, color) = match usage.access {
                                    Access::Read => ("R", Color::Accent),
                                    Access::Write => ("W", Color::Warning),
                                    Access::Unknown => ("·", Color::Muted),
                                };
                                row.id(("usage", index))
                                    .pl_5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .when(this.selected == Some(index), |row| {
                                        row.bg(colors.element_selected)
                                    })
                                    .hover(|row| row.bg(colors.element_hover))
                                    .child(div().w(px(12.)).child(
                                        Label::new(mark).size(LabelSize::Small).color(color),
                                    ))
                                    .child(
                                        h_flex().w(px(36.)).justify_end().child(
                                            Label::new(location.line_number.to_string())
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .child(render_matched_line(location, cx)),
                                    )
                                    .on_click(cx.listener(
                                        move |this, event: &gpui::ClickEvent, window, cx| {
                                            window.focus(&this.focus, cx);
                                            this.select(index, window, cx);
                                            if event.click_count() > 1 {
                                                this.jump(window, cx);
                                            }
                                        },
                                    ))
                                    .into_any_element()
                            }
                        })
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let body = if self.selected.is_some() {
            h_flex()
                .size_full()
                .child(div().w(gpui::relative(0.43)).h_full().p_1().child(list))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .h_full()
                        .border_l_1()
                        .border_color(colors.border_variant)
                        .child(self.preview.render(PreviewLayout::Right, cx)),
                )
                .into_any_element()
        } else {
            h_flex()
                .size_full()
                .justify_center()
                .child(
                    Label::new(label(if self.loading {
                        "Finding usages…"
                    } else {
                        "No matches"
                    }))
                    .color(Color::Muted),
                )
                .into_any_element()
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(body))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if !this.focus.is_focused(window) {
                    return;
                }
                let Some(row) = this.selected else { return };
                match event.keystroke.key.as_str() {
                    "enter" => this.jump(window, cx),
                    "up" | "down" => {
                        let next = if event.keystroke.key == "up" {
                            (0..row).rev().find(|index| this.usage(*index).is_some())
                        } else {
                            (row + 1..this.rows.len()).find(|index| this.usage(*index).is_some())
                        };
                        if let Some(index) = next {
                            this.select(index, window, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
    }
}
