use super::*;
use futures::channel::oneshot;
use gpui::{AsyncWindowContext, DismissEvent};
use settings::UiLanguage;
use ui::{Modal, ModalFooter, ModalHeader, prelude::*};
use workspace::ModalView;

impl Editor {
    pub(super) fn rename_review(
        &self,
        project: Entity<Project>,
        buffer: Entity<Buffer>,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> project::RenameReview {
        let (sender, receiver) = oneshot::channel::<(lsp::WorkspaceEdit, oneshot::Sender<bool>)>();
        let version = buffer.read(cx).version();
        let task = cx.spawn_in(window, async move |editor, cx| {
            if let Ok((edit, decision)) = receiver.await {
                let confirmed = review(editor, project, title, edit, cx).await?;
                if confirmed {
                    check_version(&buffer, &version, cx)?;
                    decision
                        .send(true)
                        .map_err(|_| anyhow::anyhow!("Rename request expired"))?;
                }
            }
            anyhow::Ok(())
        });
        self.detach_and_notify_err(task, window, cx);
        sender
    }

    pub(super) fn review_refactoring(
        &self,
        project: Entity<Project>,
        buffer: Entity<Buffer>,
        mut item: CodeActionsItem,
        context: task::TaskContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let version = buffer.read(cx).version();
        let task = cx.spawn_in(window, async move |editor, cx| {
            if let CodeActionsItem::CodeAction { action, provider } = &mut item {
                if !action.resolved && provider.id().as_ref() == "project" {
                    let store = project.read_with(cx, |project, _| project.lsp_store());
                    *action = store
                        .update(cx, |store, cx| {
                            store.resolve_code_action(&buffer, action.clone(), cx)
                        })
                        .await?;
                }
                if let Some(edit) = action.lsp_action.edit()
                    && !review(
                        editor.clone(),
                        project,
                        action.lsp_action.title().to_string(),
                        edit.clone(),
                        cx,
                    )
                    .await?
                {
                    return Ok(());
                }
            }
            check_version(&buffer, &version, cx)?;
            let task = editor.update_in(cx, |editor, window, cx| {
                editor.execute_code_action(item, buffer, context, None, window, cx)
            })?;
            if let Some(task) = task {
                task.await?;
            }
            anyhow::Ok(())
        });
        self.detach_and_notify_err(task, window, cx);
        Some(Task::ready(Ok(())))
    }
}

fn check_version(
    buffer: &Entity<Buffer>,
    version: &clock::Global,
    cx: &AsyncWindowContext,
) -> Result<()> {
    buffer.read_with(cx, |buffer, cx| {
        anyhow::ensure!(
            !buffer.read_only() && buffer.version() == *version,
            "{}",
            UiLanguage::label(cx, "Files changed. Restart refactoring.")
        );
        Ok(())
    })
}

async fn review(
    editor: WeakEntity<Editor>,
    project: Entity<Project>,
    title: String,
    edit: lsp::WorkspaceEdit,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let mut files = std::collections::BTreeMap::new();
    let mut rows = Vec::new();
    if let Some(changes) = edit.document_changes {
        let operations = match changes {
            lsp::DocumentChanges::Edits(edits) => edits
                .into_iter()
                .map(lsp::DocumentChangeOperation::Edit)
                .collect(),
            lsp::DocumentChanges::Operations(operations) => operations,
        };
        for operation in operations {
            match operation {
                lsp::DocumentChangeOperation::Edit(document) => {
                    let changes = files
                        .entry(
                            document
                                .text_document
                                .uri
                                .to_file_path()
                                .map_err(|_| anyhow::anyhow!("Invalid file URI"))?,
                        )
                        .or_insert_with(Vec::new);
                    for edit in document.edits {
                        changes.push(match edit {
                            lsp::Edit::Plain(edit) => edit,
                            lsp::Edit::Annotated(edit) => edit.text_edit,
                            lsp::Edit::Snippet(_) => anyhow::bail!("Cannot preview snippet edits"),
                        });
                    }
                }
                lsp::DocumentChangeOperation::Op(operation) => {
                    rows.push(Row::File(match operation {
                        lsp::ResourceOp::Rename(op) => {
                            format!("{} → {}", op.old_uri.as_str(), op.new_uri.as_str())
                        }
                        lsp::ResourceOp::Create(op) => format!("+ {}", op.uri.as_str()),
                        lsp::ResourceOp::Delete(op) => format!("− {}", op.uri.as_str()),
                    }))
                }
            }
        }
    } else if let Some(changes) = edit.changes {
        for (uri, changes) in changes {
            files.insert(
                uri.to_file_path()
                    .map_err(|_| anyhow::anyhow!("Invalid file URI"))?,
                changes,
            );
        }
    }
    let mut versions = Vec::new();
    for (path, changes) in files {
        let (name, buffer) = project.update(cx, |project, cx| {
            let project_path = project
                .project_path_for_absolute_path(&path, cx)
                .context("Cannot preview a file outside the project")?;
            let name = project
                .short_full_path_for_project_path(&project_path, cx)
                .unwrap_or_else(|| path.display().to_string());
            anyhow::Ok((name, project.open_buffer(project_path, cx)))
        })?;
        let buffer = buffer.await?;
        let snapshot = buffer.read_with(cx, |buffer, _| buffer.snapshot());
        versions.push((buffer, snapshot.version().clone()));
        rows.push(Row::File(name));
        rows.extend(
            cx.background_spawn(async move { diff(&snapshot.text(), changes) })
                .await?,
        );
    }
    let Some(workspace) = editor.read_with(cx, |editor, _| editor.workspace())? else {
        return Ok(false);
    };
    if show_review(workspace.downgrade(), title, rows, cx)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    for (buffer, version) in &versions {
        check_version(buffer, version, cx)?;
    }
    Ok(true)
}

async fn show_review(
    workspace: WeakEntity<Workspace>,
    title: String,
    rows: Vec<Row>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Vec<usize>>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let (decision, receiver) = oneshot::channel();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| Review {
            title,
            rows,
            scope: None,
            decision: Some(decision),
            focus: cx.focus_handle(),
            scroll: Default::default(),
            page: 0,
        });
    })?;
    Ok(receiver.await.unwrap_or(None))
}

impl Editor {
    pub fn review_project_replacements(
        &self,
        workspace: WeakEntity<Workspace>,
        matches: Vec<Range<Anchor>>,
        query: project::search::SearchQuery,
        template: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<Vec<(Range<Anchor>, Arc<str>)>>>> {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let mut files = std::collections::HashMap::new();
        let mut versions = Vec::new();
        for buffer in self.buffer.read(cx).all_buffers_iter() {
            let source = buffer.read(cx);
            let name = source
                .file()
                .map(|file| file.full_path(cx).display().to_string())
                .unwrap_or_else(|| source.remote_id().to_string());
            files.insert(source.remote_id(), name);
            versions.push((buffer.clone(), source.version()));
        }
        let replacing = query.replacement().is_some();
        let pattern = template.as_deref().unwrap_or(query.as_str());
        let title = if let Some(replacement) = query.replacement() {
            format!(
                "{} · {} → {}",
                UiLanguage::label(cx, "Replace in Files"),
                pattern,
                replacement
            )
        } else {
            pattern.to_string()
        };
        let invalid = UiLanguage::label(cx, "Check template variables and overlapping matches");
        let empty = UiLanguage::label(cx, "No syntax nodes match the template");
        let build = cx.background_spawn(async move {
            let mut rows = Vec::new();
            if matches
                .iter()
                .any(|range| !range.start.is_valid(&snapshot) || !range.end.is_valid(&snapshot))
            {
                anyhow::bail!("Search results changed");
            }
            let edits = if let Some(template) = template {
                let edits = crate::ferron_template::edits(
                    &snapshot,
                    &matches,
                    &template,
                    query.replacement(),
                    invalid,
                )?;
                anyhow::ensure!(!edits.is_empty(), "{empty}");
                edits
            } else if replacing {
                let edits = crate::items::replacement_edits(&snapshot, &mut matches.iter(), &query);
                anyhow::ensure!(edits.len() == matches.len(), "Search results changed");
                edits
            } else {
                matches
                    .into_iter()
                    .map(|range| (range, Arc::<str>::from("")))
                    .collect()
            };
            let mut previous_file = None;
            for (index, (range, replacement)) in edits.iter().cloned().enumerate() {
                let first = range.start.to_point(&snapshot);
                let (buffer, local) = snapshot
                    .buffer_line_for_row(multi_buffer::MultiBufferRow(first.row))
                    .context("Missing search buffer")?;
                let id = buffer.remote_id();
                if previous_file != Some(id) {
                    rows.push(Row::File(files.get(&id).context("Missing file")?.clone()));
                    previous_file = Some(id);
                }
                let last = range.end.to_point(&snapshot);
                let start = snapshot.clip_point(
                    Point::new(first.row, first.column.saturating_sub(100)),
                    Bias::Right,
                );
                let end = snapshot.clip_point(
                    Point::new(
                        last.row,
                        snapshot
                            .line_len(multi_buffer::MultiBufferRow(last.row))
                            .min(last.column.saturating_add(100)),
                    ),
                    Bias::Left,
                );
                let before: String = snapshot.text_for_range(start..end).collect();
                let after = replacing.then(|| {
                    let mut text: String = snapshot.text_for_range(start..first).collect();
                    text.push_str(&replacement);
                    text.extend(snapshot.text_for_range(last..end));
                    text
                });
                let (_, offset) = snapshot
                    .point_to_buffer_offset(first)
                    .context("Missing syntax buffer")?;
                let length = range
                    .end
                    .to_offset(&snapshot)
                    .0
                    .checked_sub(range.start.to_offset(&snapshot).0)
                    .context("Invalid match range")?;
                let bytes = offset.0..offset.0 + length;
                let scope = buffer.syntax_ancestor(bytes.clone()).and_then(|node| {
                    let mut node = node.descendant_for_byte_range(bytes.start, bytes.end)?;
                    loop {
                        if let Some(scope) = scope_for_kind(node.kind()) {
                            return Some(scope);
                        }
                        if matches!(
                            node.kind(),
                            "block"
                                | "statement_block"
                                | "class_body"
                                | "function_body"
                                | "arguments"
                                | "argument_list"
                        ) {
                            return None;
                        }
                        node = node.parent()?;
                    }
                });
                rows.push(Row::Hit {
                    range: index,
                    scope,
                    selected: true,
                    position: format!(
                        "{}:{}",
                        local.start.row + 1,
                        snapshot
                            .text_for_range(Point::new(first.row, 0)..first)
                            .flat_map(str::chars)
                            .count()
                            + 1
                    ),
                    before,
                    after,
                });
            }
            anyhow::Ok((rows, edits))
        });
        cx.spawn_in(window, async move |_, cx| {
            let (rows, edits) = build.await?;
            let Some(selected) = show_review(workspace, title, rows, cx).await? else {
                return Ok(None);
            };
            let mut selected = selected.iter().peekable();
            let selected = edits
                .into_iter()
                .enumerate()
                .filter_map(|(index, edit)| selected.next_if(|item| **item == index).map(|_| edit))
                .collect();
            if !replacing {
                return Ok(Some(selected));
            }
            for (buffer, version) in &versions {
                check_version(buffer, version, cx)?;
            }
            Ok(Some(selected))
        })
    }
}

fn scope_for_kind(kind: &str) -> Option<&'static str> {
    if kind.contains("comment") {
        Some("Comments")
    } else if kind.contains("string") || kind == "template_literal" {
        Some("Strings")
    } else if matches!(
        kind,
        "call"
            | "call_expression"
            | "method_invocation"
            | "method_call_expression"
            | "function_call"
            | "macro_invocation"
    ) {
        Some("Function calls")
    } else if kind.ends_with("_declaration")
        || kind.ends_with("_definition")
        || matches!(
            kind,
            "function_item"
                | "struct_item"
                | "enum_item"
                | "let_statement"
                | "assignment"
                | "variable_declarator"
        )
    {
        Some("Declarations")
    } else {
        None
    }
}

enum Row {
    Hit {
        range: usize,
        scope: Option<&'static str>,
        selected: bool,
        position: String,
        before: String,
        after: Option<String>,
    },
    File(String),
    Change(u32, String, String),
}

fn diff(source: &str, mut edits: Vec<lsp::TextEdit>) -> Result<Vec<Row>> {
    let mut starts = vec![0];
    starts.extend(source.match_indices('\n').map(|(index, _)| index + 1));
    let offset = |position: lsp::Position| -> Result<usize> {
        let start = *starts.get(position.line as usize).context("Invalid line")?;
        let line = source
            .get(start..)
            .context("Invalid offset")?
            .split('\n')
            .next()
            .unwrap_or_default();
        let mut units = 0;
        for (index, character) in line.char_indices() {
            if units == position.character {
                return Ok(start + index);
            }
            units += character.len_utf16() as u32;
        }
        anyhow::ensure!(units == position.character, "Invalid UTF-16 column");
        Ok(start + line.len())
    };
    edits.sort_by_key(|edit| (edit.range.start, edit.range.end));
    edits.dedup();
    let mut rows = Vec::new();
    let mut edits = edits.into_iter().peekable();
    while let Some(mut edit) = edits.next() {
        let line = edit.range.start.line;
        let start = *starts.get(line as usize).context("Invalid line")?;
        let mut cursor = start;
        let mut after = String::new();
        loop {
            let from = offset(edit.range.start)?;
            after.push_str(source.get(cursor..from).context("Overlapping edits")?);
            after.push_str(&edit.new_text);
            cursor = offset(edit.range.end)?;
            anyhow::ensure!(cursor >= from, "Invalid range");
            if let Some(next) = edits.next_if(|next| next.range.start.line == edit.range.end.line) {
                edit = next;
            } else {
                break;
            }
        }
        let end = starts
            .get(edit.range.end.line as usize + 1)
            .copied()
            .unwrap_or(source.len());
        after.push_str(source.get(cursor..end).context("Invalid end")?);
        rows.push(Row::Change(
            line + 1,
            source.get(start..end).context("Invalid range")?.to_owned(),
            after,
        ));
    }
    Ok(rows)
}

const PAGE_SIZE: usize = 60;

struct Review {
    page: usize,
    focus: FocusHandle,
    scope: Option<&'static str>,
    decision: Option<oneshot::Sender<Option<Vec<usize>>>>,
    title: String,
    rows: Vec<Row>,
    scroll: gpui::ScrollHandle,
}
impl EventEmitter<DismissEvent> for Review {}
impl ModalView for Review {}
impl Focusable for Review {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Review {
    fn visible(&self) -> Vec<usize> {
        let mut visible = Vec::new();
        let mut file = None;
        for (index, row) in self.rows.iter().enumerate() {
            match row {
                Row::File(_) if self.scope.is_some() => file = Some(index),
                Row::Hit { scope, .. } if self.scope.is_some() && self.scope != *scope => continue,
                _ => {
                    visible.extend(file.take());
                    visible.push(index);
                }
            }
        }
        visible
    }

    fn checkbox(
        &self,
        id: usize,
        index: usize,
        end: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let mut count = 0;
        let mut checked = 0;
        for row in self.rows.get(index..end).unwrap_or_default() {
            if let Row::Hit {
                scope, selected, ..
            } = row
                && (self.scope.is_none() || self.scope == *scope)
            {
                count += 1;
                checked += usize::from(*selected);
            }
        }
        let state = if checked == 0 {
            ui::ToggleState::Unselected
        } else if checked == count {
            ui::ToggleState::Selected
        } else {
            ui::ToggleState::Indeterminate
        };
        ui::Checkbox::new(("include", id), state).on_click(cx.listener(move |this, _, _, cx| {
            if let Some(rows) = this.rows.get_mut(index..end) {
                for row in rows {
                    if let Row::Hit {
                        scope, selected, ..
                    } = row
                        && (this.scope.is_none() || this.scope == *scope)
                    {
                        *selected = checked != count;
                    }
                }
            }
            cx.notify();
        }))
    }

    fn change_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.page = if forward {
            (self.page + 1).min(self.visible().len().saturating_sub(1) / PAGE_SIZE)
        } else {
            self.page.saturating_sub(1)
        };
        self.scroll.set_offset(Default::default());
        cx.notify();
    }

    fn finish(&mut self, apply: bool, cx: &mut Context<Self>) {
        let mut selected = Vec::new();
        let mut replacing = false;
        for row in &self.rows {
            if let Row::Hit {
                scope,
                selected: included,
                range,
                after,
                ..
            } = row
            {
                replacing = after.is_some();
                if replacing && *included && (self.scope.is_none() || self.scope == *scope) {
                    selected.push(*range);
                }
            }
        }
        if apply && replacing && selected.is_empty() {
            return;
        }
        if let Some(decision) = self.decision.take()
            && decision.send(apply.then_some(selected)).is_err()
        {
            log::warn!("Review request expired");
        }
        cx.emit(DismissEvent);
    }
}
impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let colors = cx.theme().colors();
        let mut height = 152.;
        let mut modal = Modal::new("refactoring-review", Some(self.scroll.clone())).header(
            ModalHeader::new()
                .headline(label(
                    if self
                        .rows
                        .iter()
                        .any(|row| matches!(row, Row::Hit { after: None, .. }))
                    {
                        "Structural search"
                    } else {
                        "Change preview"
                    },
                ))
                .description(self.title.clone()),
        );
        let visible = self.visible();
        let search = self.rows.iter().find_map(|row| match row {
            Row::Hit { after, .. } => Some(after.is_some()),
            _ => None,
        });
        let replacing = search == Some(true);
        let selected = visible
            .iter()
            .filter(|index| {
                matches!(
                    self.rows.get(**index),
                    Some(Row::Hit { selected: true, .. })
                )
            })
            .count();
        if search.is_some() {
            height += 48.;
            let mut filters = h_flex().flex_wrap().gap_1().px_3().py_1();
            for scope in [
                None,
                Some("Function calls"),
                Some("Declarations"),
                Some("Strings"),
                Some("Comments"),
            ] {
                if scope.is_some()
                    && !self
                        .rows
                        .iter()
                        .any(|row| matches!(row, Row::Hit { scope: Some(_), .. }))
                {
                    break;
                }
                let name = scope.unwrap_or("All");
                filters = filters.child(
                    Button::new(name, label(name))
                        .toggle_state(self.scope == scope)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.scope = scope;
                            this.page = 0;
                            this.scroll.set_offset(Default::default());
                            cx.notify();
                        })),
                );
            }
            let total = visible
                .iter()
                .filter(|index| matches!(self.rows.get(**index), Some(Row::Hit { .. })))
                .count();
            filters = filters
                .child(div().flex_1())
                .when(replacing && total > 0, |row| {
                    row.child(self.checkbox(self.rows.len(), 0, self.rows.len(), cx))
                });
            modal = modal.child(
                filters.child(
                    Label::new(if replacing {
                        format!("{selected} / {total}")
                    } else {
                        total.to_string()
                    })
                    .color(Color::Muted),
                ),
            );
            if total == 0 {
                height += 44.;
                modal = modal.child(
                    div()
                        .px_3()
                        .child(Label::new(label("No matches")).color(Color::Muted)),
                );
            }
        }
        let start = self.page * PAGE_SIZE;
        let page = visible.get(start..).unwrap_or_default();
        let heading = page.first().and_then(|index| {
            if matches!(self.rows.get(*index), Some(Row::File(_))) {
                None
            } else {
                self.rows
                    .get(..*index)?
                    .iter()
                    .rposition(|row| matches!(row, Row::File(_)))
            }
        });
        for index in heading
            .into_iter()
            .chain(page.iter().take(PAGE_SIZE).copied())
        {
            let Some(row) = self.rows.get(index) else {
                continue;
            };
            modal = match row {
                Row::File(path) => {
                    height += 40.;
                    modal.child(
                        h_flex()
                            .px_3()
                            .py_1()
                            .gap_2()
                            .bg(colors.element_background)
                            .when(replacing, |row| {
                                let end = self
                                    .rows
                                    .iter()
                                    .enumerate()
                                    .skip(index + 1)
                                    .find(|(_, row)| matches!(row, Row::File(_)))
                                    .map_or(self.rows.len(), |(i, _)| i);
                                row.child(self.checkbox(index, index, end, cx))
                            })
                            .child(Label::new(path.clone()).color(Color::Accent)),
                    )
                }
                Row::Hit {
                    range,
                    position,
                    before,
                    after,
                    selected,
                    ..
                } => {
                    height += 16.
                        + 24.
                            * (before.lines().count().max(1)
                                + after.as_ref().map_or(0, |text| text.lines().count().max(1)))
                                as f32;
                    let content = v_flex()
                        .flex_1()
                        .min_w_0()
                        .font_family(ThemeSettings::get_global(cx).buffer_font.family.clone())
                        .child(
                            div()
                                .text_color(
                                    if replacing {
                                        Color::Error
                                    } else {
                                        Color::Default
                                    }
                                    .color(cx),
                                )
                                .child(before.clone()),
                        )
                        .when_some(after.as_ref(), |row, after| {
                            row.child(
                                div()
                                    .text_color(Color::Success.color(cx))
                                    .child(after.clone()),
                            )
                        });
                    modal.child(
                        h_flex()
                            .items_start()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .when(replacing, |row| {
                                row.child(self.checkbox(index, index, index + 1, cx))
                            })
                            .child(Label::new(position.clone()).color(Color::Muted))
                            .child(content.when(!*selected, |row| row.opacity(0.45)))
                            .id(("hit", index))
                            .when(!replacing, |row| {
                                let range = *range;
                                row.cursor_pointer()
                                    .hover(|row| row.bg(colors.element_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(decision) = this.decision.take()
                                            && decision.send(Some(vec![range])).is_err()
                                        {
                                            log::warn!("Search expired");
                                        }
                                        cx.emit(DismissEvent);
                                    }))
                            }),
                    )
                }
                Row::Change(line, before, after) => {
                    height += 12.
                        + 24.
                            * (before.lines().count().max(1) + after.lines().count().max(1)) as f32;
                    let block = |sign: &str, text: &str, color: Color| {
                        h_flex()
                            .items_start()
                            .px_3()
                            .gap_2()
                            .child(Label::new(format!("{line} {sign}")).color(color))
                            .child(
                                div()
                                    .flex_1()
                                    .font_family(
                                        ThemeSettings::get_global(cx).buffer_font.family.clone(),
                                    )
                                    .text_color(color.color(cx))
                                    .child(text.strip_suffix('\n').unwrap_or(text).to_string()),
                            )
                    };
                    modal.child(
                        v_flex()
                            .child(block("−", before, Color::Error))
                            .child(block("+", after, Color::Success)),
                    )
                }
            };
        }
        let pages = visible.len().div_ceil(PAGE_SIZE);
        let mut footer = ModalFooter::new();
        if pages > 1 {
            footer = footer.start_slot(
                h_flex()
                    .gap_2()
                    .child(
                        IconButton::new("previous-page", IconName::ChevronLeft)
                            .disabled(self.page == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.change_page(false, cx))),
                    )
                    .child(Label::new(format!("{} / {}", self.page + 1, pages)))
                    .child(
                        IconButton::new("next-page", IconName::ChevronRight)
                            .disabled(self.page + 1 >= pages)
                            .on_click(cx.listener(|this, _, _, cx| this.change_page(true, cx))),
                    ),
            );
        }
        let footer = footer.end_slot(
            h_flex()
                .gap_2()
                .when(search != Some(false), |row| {
                    row.child(
                        Button::new("cancel", label("Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.finish(false, cx))),
                    )
                })
                .child(
                    Button::new(
                        "apply",
                        if replacing {
                            format!("{} ({selected})", label("Apply"))
                        } else if search.is_some() {
                            label("Close").to_string()
                        } else {
                            label("Apply").to_string()
                        },
                    )
                    .disabled(replacing && selected == 0)
                    .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                    .on_click(cx.listener(|this, _, _, cx| this.finish(true, cx))),
                ),
        );
        let size = window.viewport_size();
        v_flex()
            .track_focus(&self.focus)
            .key_context("FerronRefactoringReview")
            .occlude()
            .elevation_3(cx)
            .w(px(850.).min(size.width * 0.88))
            .h(px(height).min(size.height * 0.7))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.finish(true, cx)))
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| this.finish(false, cx)))
            .child(modal.footer(footer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(start: u32, end: u32, new_text: &str) -> lsp::TextEdit {
        lsp::TextEdit {
            range: lsp::Range::new(lsp::Position::new(0, start), lsp::Position::new(0, end)),
            new_text: new_text.into(),
        }
    }

    #[test]
    fn groups_edits_using_original_utf16_positions() -> Result<()> {
        let changes = diff(
            "😀a + a\n",
            vec![edit(6, 7, "sum"), edit(2, 3, "sum"), edit(2, 3, "sum")],
        )?;
        assert!(
            matches!(changes.as_slice(), [Row::Change(1,before,after)] if before=="😀a + a\n" && after=="😀sum + sum\n")
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_and_overlapping_edits() {
        assert!(diff("😀a", vec![edit(1, 2, "")]).is_err());
        assert!(diff("abc", vec![edit(0, 2, ""), edit(1, 3, "")]).is_err());
        assert!(diff("abc", vec![edit(0, 4, "")]).is_err());
    }

    #[test]
    fn keeps_context_around_multiline_replacements() -> Result<()> {
        let mut change = edit(1, 1, " = ");
        change.range.end.line = 1;
        let changes = diff("a\n b\n", vec![change])?;
        assert!(
            matches!(changes.as_slice(), [Row::Change(1,before,after)] if before=="a\n b\n" && after=="a = b\n")
        );
        Ok(())
    }
}

#[derive(PartialEq)]
struct InspectionFile {
    inode: u64,
    mtime: fs::MTime,
    bytes: Vec<u8>,
}

impl InspectionFile {
    async fn read(fs: &dyn fs::Fs, path: &std::path::Path, stale: &str) -> Result<Self> {
        let metadata = fs.metadata(path).await?.context(stale.to_owned())?;
        anyhow::ensure!(
            !metadata.is_dir && !metadata.is_symlink && !metadata.is_fifo && metadata.is_writable,
            "{stale}"
        );
        let bytes = fs.load_bytes(path).await?;
        anyhow::ensure!(bytes.len() as u64 == metadata.len, "{stale}");
        Ok(Self {
            inode: metadata.inode,
            mtime: metadata.mtime,
            bytes,
        })
    }
}

impl Editor {
    pub async fn review_inspection_edits(
        workspace: WeakEntity<Workspace>,
        title: String,
        files: Vec<(
            Entity<Buffer>,
            std::path::PathBuf,
            language::BufferSnapshot,
            Vec<lsp::TextEdit>,
        )>,
        cx: &mut AsyncWindowContext,
    ) -> Result<Option<project::ProjectTransaction>> {
        let (fs, stale) = workspace.read_with(cx, |workspace, cx| {
            (
                workspace.project().read(cx).fs().clone(),
                UiLanguage::label(cx, "File changed during inspection"),
            )
        })?;
        let mut disk = std::collections::BTreeMap::new();
        for (buffer, path, snapshot, _) in &files {
            check_version(buffer, snapshot.version(), cx)?;
            let (mtime, dirty, encoding) = buffer.read_with(cx, |buffer, _| {
                (
                    buffer.saved_mtime(),
                    buffer.has_unsaved_edits(),
                    buffer.encoding(),
                )
            });
            let original = InspectionFile::read(fs.as_ref(), path, stale).await?;
            anyhow::ensure!(mtime == Some(original.mtime), "{stale}");
            if !dirty {
                let (decoded, _, invalid) = encoding.decode(&original.bytes);
                anyhow::ensure!(
                    !invalid && decoded.replace("\r\n", "\n") == snapshot.text(),
                    "{stale}"
                );
            }
            anyhow::ensure!(disk.insert(path.clone(), original).is_none(), "{stale}");
        }
        let (rows, edits) = cx
            .background_spawn(async move {
                let mut rows = Vec::new();
                let mut edits = Vec::new();
                for (buffer, path, snapshot, changes) in files {
                    let source = snapshot.text();
                    let mut starts = vec![0];
                    starts.extend(source.match_indices('\n').map(|(index, _)| index + 1));
                    let mut last = 0;
                    rows.push(Row::File(path.display().to_string()));
                    for row in diff(&source, changes)? {
                        let Row::Change(line, before, after) = row else {
                            continue;
                        };
                        let start = *starts.get(line as usize - 1).context("Invalid line")?;
                        anyhow::ensure!(start >= last, "Overlapping edits");
                        last = start + before.len();
                        if before == after {
                            continue;
                        }
                        rows.push(Row::Hit {
                            range: edits.len(),
                            scope: None,
                            selected: true,
                            position: line.to_string(),
                            before,
                            after: Some(after.clone()),
                        });
                        edits.push((
                            buffer.clone(),
                            path.clone(),
                            snapshot.version().clone(),
                            start..last,
                            after,
                        ));
                    }
                }
                anyhow::Ok((rows, edits))
            })
            .await?;
        if edits.is_empty() {
            return Ok(Some(project::ProjectTransaction::default()));
        }
        let Some(selected) = show_review(workspace, title, rows, cx).await? else {
            return Ok(None);
        };
        // A filesystem notification may be queued behind the confirmation keystroke.
        let mut changed = Vec::new();
        for index in &selected {
            let (buffer, path, version, _, _) = edits.get(*index).context("Invalid selection")?;
            if let Some(original) = disk.remove(path) {
                let current = InspectionFile::read(fs.as_ref(), path, stale).await;
                if !current.as_ref().is_ok_and(|current| current == &original) {
                    changed.push((buffer, path, version, current));
                }
            }
        }
        if !changed.is_empty() {
            for (buffer, path, version, current) in changed {
                let Some(current) = current.log_err() else {
                    continue;
                };
                let reload = buffer.update(cx, |state, cx| {
                    if state
                        .file()
                        .and_then(|file| file.file_system_abs_path(cx))
                        .as_ref()
                        != Some(path)
                    {
                        return None;
                    }
                    // Content can change without an mtime change. The watcher may never reload it.
                    if state.has_unsaved_edits() {
                        state.set_conflict();
                        cx.notify();
                    } else if state.version() == *version
                        && state.saved_mtime() == Some(current.mtime)
                    {
                        return Some(state.reload(cx));
                    }
                    None
                });
                if let Some(reload) = reload {
                    reload.await.log_err();
                }
            }
            anyhow::bail!("{stale}");
        }
        // Validate the entire selection after the last await, before any mutation.
        cx.update(|_, cx| -> Result<_> {
            let mut grouped = std::collections::HashMap::<Entity<Buffer>, Vec<_>>::new();
            for index in selected {
                let (buffer, path, version, range, text) =
                    edits.get(index).context("Invalid selection")?;
                let state = buffer.read(cx);
                anyhow::ensure!(
                    !state.read_only()
                        && !state.has_conflict()
                        && state.version() == *version
                        && state
                            .file()
                            .and_then(|file| file.file_system_abs_path(cx))
                            .as_ref()
                            == Some(path),
                    "{stale}"
                );
                grouped
                    .entry(buffer.clone())
                    .or_default()
                    .push((range.clone(), text.clone()));
            }
            let mut transaction = project::ProjectTransaction::default();
            for (buffer, changes) in grouped {
                let edit = buffer.update(cx, |buffer, cx| {
                    buffer.finalize_last_transaction();
                    buffer.start_transaction();
                    buffer.edit(changes, None, cx);
                    let id = buffer.end_transaction(cx)?;
                    buffer.finalize_last_transaction();
                    buffer.get_transaction(id).cloned()
                });
                if let Some(edit) = edit {
                    transaction.0.insert(buffer, edit);
                }
            }
            Ok(Some(transaction))
        })?
    }
}
