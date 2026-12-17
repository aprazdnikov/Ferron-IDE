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
    if !show_review(workspace.downgrade(), title, rows, cx).await? {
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
) -> Result<bool> {
    if rows.is_empty() {
        return Ok(false);
    }
    let (decision, receiver) = oneshot::channel();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| Review {
            title,
            rows,
            decision: Some(decision),
            focus: cx.focus_handle(),
            scroll: Default::default(),
            page: 0,
        });
    })?;
    Ok(receiver.await.unwrap_or(false))
}

impl Editor {
    pub fn review_project_replacements(
        &self,
        workspace: WeakEntity<Workspace>,
        matches: Vec<Range<Anchor>>,
        query: project::search::SearchQuery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool>> {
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
        let title = format!(
            "{}  ·  {} → {}  ·  {}",
            UiLanguage::label(cx, "Replace in Files"),
            query.as_str(),
            query.replacement().unwrap_or_default(),
            matches.len()
        );
        let build = cx.background_spawn(async move {
            let mut rows = Vec::new();
            if matches
                .iter()
                .any(|range| !range.start.is_valid(&snapshot) || !range.end.is_valid(&snapshot))
            {
                anyhow::bail!("Search results changed");
            }
            let edits = crate::items::replacement_edits(&snapshot, &mut matches.iter(), &query);
            let mut edits = edits.into_iter().peekable();
            let mut previous_file = None;
            while let Some((mut range, mut replacement)) = edits.next() {
                let first = range.start.to_point(&snapshot);
                let (buffer, local) = snapshot
                    .buffer_line_for_row(multi_buffer::MultiBufferRow(first.row))
                    .context("Missing search buffer")?;
                let id = buffer.remote_id();
                if previous_file != Some(id) {
                    rows.push(Row::File(files.get(&id).context("Missing file")?.clone()));
                    previous_file = Some(id);
                }
                let start = Point::new(first.row, 0);
                let mut cursor = start;
                let mut after = String::new();
                loop {
                    let from = range.start.to_point(&snapshot);
                    anyhow::ensure!(cursor <= from, "Overlapping search matches");
                    after.extend(snapshot.text_for_range(cursor..from));
                    after.push_str(&replacement);
                    cursor = range.end.to_point(&snapshot);
                    if let Some(next) = edits
                        .next_if(|(range, _)| range.start.to_point(&snapshot).row == cursor.row)
                    {
                        (range, replacement) = next;
                    } else {
                        break;
                    }
                }
                let end = Point::new(
                    cursor.row,
                    snapshot.line_len(multi_buffer::MultiBufferRow(cursor.row)),
                );
                after.extend(snapshot.text_for_range(cursor..end));
                rows.push(Row::Change(
                    local.start.row + 1,
                    snapshot.text_for_range(start..end).collect(),
                    after,
                ));
            }
            anyhow::Ok(rows)
        });
        cx.spawn_in(window, async move |_, cx| {
            if !show_review(workspace, title, build.await?, cx).await? {
                return Ok(false);
            }
            for (buffer, version) in &versions {
                check_version(buffer, version, cx)?;
            }
            Ok(true)
        })
    }
}

enum Row {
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
    decision: Option<oneshot::Sender<bool>>,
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
    fn change_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.page = if forward {
            (self.page + 1).min(self.rows.len().saturating_sub(1) / PAGE_SIZE)
        } else {
            self.page.saturating_sub(1)
        };
        self.scroll.set_offset(Default::default());
        cx.notify();
    }

    fn finish(&mut self, apply: bool, cx: &mut Context<Self>) {
        if let Some(decision) = self.decision.take()
            && decision.send(apply).is_err()
        {
            log::warn!("Refactoring request expired");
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
                .headline(label("Change preview"))
                .description(self.title.clone()),
        );
        let start = self.page * PAGE_SIZE;
        let page = self.rows.get(start..).unwrap_or_default();
        let heading = if matches!(page.first(), Some(Row::Change(..))) {
            self.rows
                .get(..start)
                .and_then(|rows| rows.iter().rev().find(|row| matches!(row, Row::File(_))))
        } else {
            None
        };
        for row in heading.into_iter().chain(page.iter().take(PAGE_SIZE)) {
            modal = match row {
                Row::File(path) => {
                    height += 40.;
                    modal.child(
                        h_flex()
                            .px_3()
                            .py_1()
                            .bg(colors.element_background)
                            .child(Label::new(path.clone()).color(Color::Accent)),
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
        let pages = self.rows.len().div_ceil(PAGE_SIZE);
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
                .child(
                    Button::new("cancel", label("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.finish(false, cx))),
                )
                .child(
                    Button::new("apply", label("Apply"))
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
