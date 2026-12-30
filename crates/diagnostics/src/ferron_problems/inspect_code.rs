use super::*;
use project::lsp_store::OpenLspBufferHandle;
use std::collections::BTreeMap;

const PAGE: usize = 200;
const MAX_SIZE: u64 = 1024 * 1024;
type Category = (String, String, String);
#[derive(Default)]
pub(super) struct Groups(BTreeMap<Category, Vec<Problem>>);

impl Groups {
    pub(super) fn contains(&self, category: &Category) -> bool {
        self.0.contains_key(category)
    }
    pub(super) fn add(
        &mut self,
        language: &str,
        diagnostic: &language::Diagnostic,
        problem: Problem,
    ) {
        let key = (
            language.to_owned(),
            diagnostic.source.as_deref().unwrap_or("LSP").to_owned(),
            diagnostic
                .code
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        );
        self.0.entry(key).or_default().push(problem);
    }
    pub(super) fn rows(&self, scan: &mut Scan) -> Vec<Problem> {
        if scan
            .category
            .as_ref()
            .is_some_and(|key| !self.0.contains_key(key))
        {
            scan.category = None;
            scan.confirm = None;
        }
        let mut rows: Vec<_> = self
            .0
            .iter()
            .filter(|(key, _)| {
                scan.category
                    .as_ref()
                    .is_none_or(|selected| selected == *key)
            })
            .flat_map(|(_, rows)| rows.iter().cloned())
            .collect();
        rows.sort_by(|a, b| {
            (a.warning, &a.target, &a.message).cmp(&(b.warning, &b.target, &b.message))
        });
        rows.dedup();
        rows
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Scope {
    #[default]
    Project,
    Tabs,
    File,
}

#[derive(Clone, Copy, Default)]
enum FileResult {
    #[default]
    Waiting,
    Missing,
    Reported(usize),
}

#[derive(Default)]
struct Batch {
    count: usize,
    missing: usize,
    waiting: usize,
    failed: bool,
    pending: Vec<lsp::LanguageServerId>,
}

impl Batch {
    fn incomplete(&self) -> bool {
        self.failed || !self.pending.is_empty() || self.missing > 0 || self.waiting > 0
    }
}

#[derive(Default)]
pub(super) struct Scan {
    scope: Scope,
    category: Option<Category>,
    buffers: BTreeMap<ProjectPath, (Entity<Buffer>, OpenLspBufferHandle)>,
    paths: Vec<ProjectPath>,
    offset: usize,
    processed: usize,
    summaries: BTreeMap<usize, Batch>,
    results: Vec<FileResult>,
    subscriptions: Vec<gpui::Subscription>,
    interrupted: bool,
    task: Option<Task<()>>,
    started: bool,

    skipped: usize,
    failures: Vec<String>,
    pub(super) confirm: Option<BTreeSet<ProjectPath>>,
    fixing: bool,
    changed: Option<usize>,
}
impl Scan {
    pub(super) fn ready_for_comparison(&self) -> bool {
        self.started
            && self.task.is_none()
            && !self.interrupted
            && self.failures.is_empty()
            && !self.fixing
    }
    pub(super) fn selected_category(&self) -> Option<(String, String, String)> {
        self.category.clone()
    }

    pub(super) fn includes(&self, path: &ProjectPath) -> bool {
        self.buffers.contains_key(path)
    }
    fn finish_page(&mut self, offset: usize, failed: bool) {
        let mut batch = Batch {
            failed,
            ..Default::default()
        };
        for result in self
            .results
            .get(offset..)
            .unwrap_or_default()
            .iter()
            .take(PAGE)
        {
            match result {
                FileResult::Reported(count) => batch.count += count,
                FileResult::Missing => batch.missing += 1,
                FileResult::Waiting => batch.waiting += 1,
            }
        }
        self.summaries.insert(offset, batch);
    }

    fn report(&mut self, index: usize, count: usize) {
        let Some(result) = self.results.get_mut(index) else {
            return;
        };
        let previous = std::mem::replace(result, FileResult::Reported(count));
        let offset = index / PAGE * PAGE;
        if let Some(batch) = self.summaries.get_mut(&offset) {
            match previous {
                FileResult::Reported(old) => batch.count = batch.count.saturating_sub(old),
                FileResult::Waiting => batch.waiting = batch.waiting.saturating_sub(1),
                FileResult::Missing => batch.missing = batch.missing.saturating_sub(1),
            }
            batch.count += count;
        }
    }

    pub(super) fn diagnostics_finished(&mut self, id: lsp::LanguageServerId, failed: bool) -> bool {
        let mut changed = false;
        for batch in self.summaries.values_mut() {
            if batch.pending.contains(&id) {
                batch.pending.retain(|server| *server != id);
                batch.failed |= failed;
                changed = true;
            }
        }
        changed
    }

    pub(super) fn diagnostics_updated(
        &mut self,
        path: &ProjectPath,
        project: &project::Project,
        cx: &App,
    ) {
        if let Ok(index) = self.paths.binary_search(path) {
            let summary = project.diagnostic_summary_for_path(path, cx);
            self.report(index, summary.error_count + summary.warning_count);
        }
    }

    pub(super) fn empty_label(&self) -> &'static str {
        if self.task.is_some() {
            "Waiting for language servers"
        } else if !self.started {
            "Select a scope and run the inspection"
        } else if self.interrupted {
            "Inspection interrupted"
        } else if self
            .summaries
            .get(&self.offset)
            .is_some_and(Batch::incomplete)
        {
            "Workspace diagnostics incomplete"
        } else if self.paths.is_empty() {
            "No eligible files"
        } else {
            "No errors or warnings reported"
        }
    }
}

impl ProblemsPanel {
    pub(super) fn start_scan(&mut self, offset: Option<usize>, cx: &mut Context<Self>) {
        if self.scan.fixing || self.scan.task.is_some() {
            return;
        }
        let scope = self.scan.scope;
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        if offset.is_none() {
            self.scan = Scan {
                scope,
                started: true,
                ..Default::default()
            };
        }
        self.scan.offset = offset.unwrap_or_default();
        self.scan.interrupted = false;
        self.scan.processed = 0;
        self.scan.failures.clear();
        self.scan.subscriptions.clear();
        self.scan.buffers.clear();
        self.scan.category = None;
        self.scan.confirm = None;
        self.scan.changed = None;
        self.selected = None;
        self.scan.task = Some(cx.spawn(async move |this, cx| {
            if offset.is_none() {
                let mut paths = BTreeSet::default();
                let mut skipped = 0;
                if scope == Scope::Project {
                    let (trees, languages) = project.read_with(cx, |project, cx| {
                        (
                            project
                                .visible_worktrees(cx)
                                .map(|tree| {
                                    let tree = tree.read(cx);
                                    (tree.id(), tree.snapshot())
                                })
                                .collect::<Vec<_>>(),
                            project.languages().clone(),
                        )
                    });
                    (paths, skipped) = cx
                        .background_spawn(async move {
                            for (worktree_id, tree) in trees {
                                for entry in tree.files(false, 0) {
                                    if entry.is_private
                                        || entry.is_external
                                        || entry.is_ignored
                                        || entry.is_hidden
                                        || entry.canonical_path.is_some()
                                    {
                                        continue;
                                    }
                                    if languages
                                        .language_for_file_path(entry.path.as_std_path())
                                        .is_none()
                                    {
                                        continue;
                                    }
                                    if entry.size > MAX_SIZE {
                                        skipped += 1;
                                        continue;
                                    }
                                    paths.insert(ProjectPath {
                                        worktree_id,
                                        path: entry.path.clone(),
                                    });
                                }
                            }
                            (paths, skipped)
                        })
                        .await;
                } else if let Some(owner) = workspace.upgrade() {
                    paths = owner.read_with(cx, |owner, cx| {
                        if scope == Scope::File {
                            owner
                                .active_item(cx)
                                .and_then(|item| item.project_path(cx))
                                .into_iter()
                                .collect()
                        } else {
                            owner
                                .items(cx)
                                .flat_map(|item| item.project_paths(cx))
                                .collect()
                        }
                    });
                }
                if this
                    .update(cx, |panel, cx| {
                        panel.scan.results = vec![FileResult::Waiting; paths.len()];
                        panel.scan.paths = paths.into_iter().collect();
                        panel.scan.skipped = skipped;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let store = project.read_with(cx, |project, _| project.lsp_store());
            loop {
                let mut failed = false;
                for index in 0..PAGE {
                    let Ok(Some(path)) = this.update(cx, |panel, _| {
                        panel.scan.paths.get(panel.scan.offset + index).cloned()
                    }) else {
                        break;
                    };
                    let opened = project
                        .update(cx, |project, cx| project.open_buffer(path.clone(), cx))
                        .await;
                    let result = match opened {
                        Ok(buffer) => {
                            if this
                                .update(cx, |panel, cx| {
                                    let position = panel.scan.offset + index;
                                    if let Some(result) = panel.scan.results.get_mut(position) {
                                        *result = FileResult::Waiting;
                                    }
                                    panel.scan.subscriptions.push(cx.subscribe(
                                        &buffer,
                                        move |panel, buffer, event, cx| {
                                            if matches!(
                                                event,
                                                language::BufferEvent::DiagnosticsUpdated
                                            ) {
                                                let count = diagnostic_count(buffer.read(cx));
                                                panel.scan.report(position, count);
                                                cx.notify();
                                            }
                                        },
                                    ));
                                })
                                .is_err()
                            {
                                return;
                            }
                            let handle = project.update(cx, |project, cx| {
                                project.register_buffer_with_language_servers(&buffer, cx)
                            });
                            let task = store.update(cx, |store, cx| {
                                store.pull_diagnostics_for_buffer(buffer.clone(), cx)
                            });
                            if this
                                .update(cx, |panel, _| {
                                    panel.scan.buffers.insert(path.clone(), (buffer, handle));
                                })
                                .is_err()
                            {
                                return;
                            }
                            task.await
                        }
                        Err(error) => Err(error),
                    };
                    if this
                        .update(cx, |panel, cx| {
                            panel.scan.processed += 1;
                            if let Err(error) = result {
                                failed = true;
                                panel
                                    .scan
                                    .failures
                                    .push(format!("{} — {error}", path.path.as_unix_str()));
                            }
                            if index % 10 == 0 {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        return;
                    }
                    if index % 10 == 0 {
                        futures_lite::future::yield_now().await;
                    }
                }
                let refreshed = scope != Scope::Project
                    || offset.is_some()
                    || !this
                        .read_with(cx, |panel, _| panel.scan.offset == 0)
                        .unwrap_or(false)
                    || store
                        .update(cx, |store, cx| store.pull_workspace_diagnostics_once(cx))
                        .await;
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(350))
                    .await;
                // Keep this page registered while its servers report disk diagnostics.
                let mut pending = Vec::new();
                for attempt in 0..=20 {
                    let Ok(active) = this.read_with(cx, |panel, cx| {
                        let store = store.read(cx);
                        store
                            .language_server_statuses()
                            .filter_map(|(id, status)| {
                                (status.has_pending_diagnostic_updates
                                    && panel.scan.buffers.values().any(|(buffer, _)| {
                                        store
                                            .language_server_ids_for_opened_buffer(
                                                buffer.read(cx).remote_id(),
                                            )
                                            .is_some_and(|ids| ids.contains(&id))
                                    }))
                                .then_some(id)
                            })
                            .collect::<Vec<_>>()
                    }) else {
                        return;
                    };
                    pending = active;
                    if pending.is_empty() || attempt == 20 {
                        break;
                    }
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(100))
                        .await;
                }
                let Ok(more) = this.update(cx, |panel, cx| {
                    let scan = &mut panel.scan;
                    let store = store.read(cx);
                    for (path, (buffer, _)) in &scan.buffers {
                        let buffer = buffer.read(cx);
                        let Ok(index) = scan.paths.binary_search(path) else {
                            continue;
                        };
                        let Some(result) = scan.results.get_mut(index) else {
                            continue;
                        };
                        let count = diagnostic_count(buffer);
                        if store.as_local().is_some()
                            && store
                                .language_server_ids_for_opened_buffer(buffer.remote_id())
                                .is_none_or(|ids| ids.is_empty())
                        {
                            *result = FileResult::Missing;
                        } else if count > 0 || matches!(result, FileResult::Reported(_)) {
                            *result = FileResult::Reported(count);
                        }
                    }
                    scan.finish_page(scan.offset, failed || !refreshed);
                    if let Some(batch) = scan.summaries.get_mut(&scan.offset) {
                        batch.pending = pending;
                    }
                    let more = offset.is_none() && scan.offset + PAGE < scan.paths.len();
                    if more {
                        scan.offset += PAGE;
                        scan.processed = 0;
                        scan.subscriptions.clear();
                        scan.buffers.clear();
                    } else {
                        scan.task = None;
                    }
                    cx.notify();
                    more
                }) else {
                    return;
                };
                if !more {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn result_paths(&self) -> BTreeSet<ProjectPath> {
        self.rows
            .iter()
            .filter_map(|row| row.target.as_ref().map(|(path, _, _)| path.clone()))
            .collect()
    }

    fn fix_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scan.task.is_some()
            || self.scan.fixing
            || self.filter != "Inspect Code"
            || !self.project.read(cx).is_local()
            || self.project.read(cx).is_read_only(cx)
        {
            return;
        }
        let paths = self.result_paths();
        if paths.is_empty() {
            return;
        }
        if self.scan.confirm.as_ref() != Some(&paths) {
            self.scan.confirm = Some(paths);
            cx.notify();
            return;
        }
        self.scan.confirm = None;
        let owner = self.workspace.clone();
        let Some(editor) = owner
            .upgrade()
            .and_then(|workspace| workspace.read(cx).active_item_as::<Editor>(cx))
        else {
            self.scan
                .failures
                .push(UiLanguage::label(cx, "Open a file in the editor first").into());
            cx.notify();
            return;
        };
        let project = self.project.clone();
        let buffers = paths
            .into_iter()
            .filter_map(|path| {
                let (buffer, _) = self.scan.buffers.get(&path)?;
                Some((
                    path,
                    buffer.clone(),
                    buffer.read(cx).snapshot().version().clone(),
                ))
            })
            .collect::<Vec<_>>();
        let title = UiLanguage::label(cx, "Inspect Code").to_owned();
        self.scan.fixing = true;
        self.scan.changed = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let mut files = Vec::new();
                for (path, buffer, version) in buffers {
                    let result = async {
                        let Some(absolute) =
                            project.read_with(cx, |project, cx| project.absolute_path(&path, cx))
                        else {
                            return anyhow::Ok(None);
                        };
                        let actions = project
                            .update(cx, |project, cx| {
                                let end = buffer.read(cx).len();
                                project.code_actions(
                                    &buffer,
                                    0..end,
                                    Some(vec![lsp::CodeActionKind::SOURCE_FIX_ALL]),
                                    cx,
                                )
                            })
                            .await?
                            .unwrap_or_default();
                        let store = project.read_with(cx, |project, _| project.lsp_store());
                        for action in actions.into_iter().filter(is_fix_all) {
                            let action = store
                                .update(cx, |store, cx| {
                                    store.resolve_code_action(&buffer, action, cx)
                                })
                                .await?;
                            if !is_fix_all(&action)
                                || !action
                                    .lsp_action
                                    .edit()
                                    .is_some_and(|edit| single_file_edit(edit, &absolute))
                            {
                                continue;
                            }
                            let unchanged = buffer.read_with(cx, |buffer, cx| {
                                !buffer.has_edits_since(&version)
                                    && buffer.file().is_some_and(|file| {
                                        ProjectPath::from_file(file.as_ref(), cx) == path
                                    })
                            });
                            anyhow::ensure!(
                                unchanged,
                                "{}",
                                cx.update(|_, cx| UiLanguage::label(
                                    cx,
                                    "File changed during inspection"
                                ))?
                            );
                            let Some(edit) = action.lsp_action.edit() else {
                                continue;
                            };
                            if let Some(version) =
                                document_edit(edit).and_then(|edit| edit.text_document.version)
                            {
                                let current = store.read_with(cx, |store, cx| {
                                    store.as_local().is_some_and(|local| {
                                        local.matches_document_version(
                                            buffer.read(cx),
                                            action.server_id,
                                            version,
                                        )
                                    })
                                });
                                anyhow::ensure!(
                                    current,
                                    "{}",
                                    cx.update(|_, cx| UiLanguage::label(
                                        cx,
                                        "File changed during inspection"
                                    ))?
                                );
                            }
                            let changes = plain_edits(edit)?;
                            return Ok(Some((
                                buffer.clone(),
                                absolute,
                                buffer.read_with(cx, |buffer, _| buffer.snapshot()),
                                changes,
                            )));
                        }
                        Ok(None)
                    }
                    .await;
                    match result {
                        Ok(Some(file)) => files.push(file),
                        Ok(None) => {}
                        Err(error) => anyhow::bail!("{} — {error}", path.path.as_unix_str()),
                    }
                }
                let Some(transaction) =
                    Editor::review_inspection_edits(owner.clone(), title.clone(), files, cx)
                        .await?
                else {
                    return anyhow::Ok(None);
                };
                let count = transaction.0.len();
                Editor::open_project_transaction(
                    &editor.downgrade(),
                    owner,
                    transaction,
                    title,
                    cx,
                )
                .await?;
                anyhow::Ok(Some(count))
            }
            .await;
            this.update(cx, |panel, cx| {
                panel.scan.fixing = false;
                match result {
                    Ok(count) => panel.scan.changed = count,
                    Err(error) => panel.scan.failures.push(error.to_string()),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    pub(super) fn inspect_body(
        &self,
        body: AnyElement,
        groups: Groups,
        cx: &Context<Self>,
    ) -> AnyElement {
        let label = |text| UiLanguage::label(cx, text);
        let scan = &self.scan;
        let busy = scan.task.is_some() || scan.fixing;
        let mut bar = h_flex()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant);
        for (scope, title) in [
            (Scope::Project, "Entire project"),
            (Scope::Tabs, "Open tabs"),
            (Scope::File, "Active file"),
        ] {
            bar = bar.child(
                Button::new(title, label(title))
                    .toggle_state(scope == scan.scope)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.scan.scope != scope {
                            this.scan = Scan {
                                scope,
                                ..Default::default()
                            };
                            this.selected = None;
                            cx.notify();
                        }
                    })),
            );
        }
        if scan.task.is_some() {
            bar = bar.child(Button::new("stop-scan", label("Stop inspection")).on_click(
                cx.listener(|this, _, _, cx| {
                    this.scan.interrupted = true;
                    this.scan.task = None;
                    cx.notify();
                }),
            ));
        } else {
            bar = bar.child(
                Button::new("run-scan", label("Run inspection"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.start_scan(None, cx))),
            );
            if scan.offset > 0 {
                bar = bar.child(
                    Button::new("previous-scan", label("Previous batch"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.start_scan(Some(this.scan.offset.saturating_sub(PAGE)), cx)
                        })),
                );
            }
            if scan.offset + PAGE < scan.paths.len() {
                bar = bar.child(
                    Button::new("next-scan", label("Next batch"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.start_scan(Some(this.scan.offset + PAGE), cx)
                        })),
                );
            }
        }
        if scan.started {
            bar = bar.child(
                Label::new(format!(
                    "{}  {}/{}",
                    label("Files in scope"),
                    if scan.paths.len() > PAGE && scan.processed > 0 {
                        format!("{}–{}", scan.offset + 1, scan.offset + scan.processed)
                    } else {
                        scan.processed.to_string()
                    },
                    scan.paths.len()
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            );
            if scan.skipped > 0 {
                bar = bar.child(
                    Label::new(format!("{}  {}", label("Skipped files"), scan.skipped))
                        .color(Color::Muted),
                );
            }
            bar = bar.child(
                Button::new("clear-scan", label("Clear inspection"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.scan = Scan {
                            scope: this.scan.scope,
                            ..Default::default()
                        };
                        this.selected = None;
                        cx.notify();
                    })),
            );
        }
        let paths = self.result_paths();
        let confirming = scan.confirm.as_ref() == Some(&paths);
        bar = bar.child(div().flex_1()).child(
            Button::new(
                "fix-scan",
                format!(
                    "{} · {}",
                    label(if confirming {
                        "Confirm Fix All"
                    } else {
                        "Fix all in files"
                    }),
                    paths.len()
                ),
            )
            .disabled(
                busy || paths.is_empty()
                    || !self.project.read(cx).is_local()
                    || self.project.read(cx).is_read_only(cx),
            )
            .toggle_state(confirming)
            .when(!confirming, |button| {
                button.tooltip(ui::Tooltip::text(label(
                    "Fix All may change other rules in these files",
                )))
            })
            .on_click(cx.listener(|this, _, window, cx| this.fix_scan(window, cx))),
        );
        let mut sidebar = v_flex()
            .id("scan-groups")
            .w(px(235.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(cx.theme().colors().border_variant)
            .p_1()
            .child(
                Button::new(
                    "all-rules",
                    format!(
                        "{}  {}",
                        label("All checks"),
                        groups.0.values().map(Vec::len).sum::<usize>()
                    ),
                )
                .toggle_state(scan.category.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.scan.category = None;
                    this.scan.confirm = None;
                    cx.notify();
                })),
            );
        if scan.paths.len() > PAGE {
            let total: usize = scan.summaries.values().map(|batch| batch.count).sum();
            sidebar = sidebar.child(
                Label::new(format!("{} · {total}", label("Raw diagnostics")))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
            for (&offset, batch) in &scan.summaries {
                let count = batch.count;
                sidebar = sidebar.child(
                    Button::new(
                        ("scan-page", offset),
                        format!(
                            "{}–{}  ·  {count}{}",
                            offset + 1,
                            (offset + PAGE).min(scan.paths.len()),
                            if batch.incomplete() { " …" } else { "" }
                        ),
                    )
                    .disabled(busy)
                    .when(batch.incomplete(), |button| {
                        button.tooltip(ui::Tooltip::text(label("Workspace diagnostics incomplete")))
                    })
                    .toggle_state(scan.offset == offset)
                    .on_click(cx.listener(move |this, _, _, cx| this.start_scan(Some(offset), cx))),
                );
            }
        }
        for (index, (key, rows)) in groups.0.into_iter().enumerate() {
            let (language, source, code) = &key;
            let name = format!("{language} · {source} {code}");
            sidebar = sidebar.child(
                Button::new(("scan-group", index), format!("{}  {name}", rows.len()))
                    .truncate(true)
                    .tooltip(ui::Tooltip::text(name))
                    .toggle_state(scan.category.as_ref() == Some(&key))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.scan.category = Some(key.clone());
                        this.scan.confirm = None;
                        this.selected = None;
                        cx.notify();
                    })),
            );
        }
        let mut panel = v_flex().size_full().child(bar);
        let missing: usize = scan.summaries.values().map(|batch| batch.missing).sum();
        if scan.interrupted {
            panel = panel.child(Label::new(label("Inspection interrupted")).color(Color::Warning));
        } else if missing > 0 {
            panel = panel.child(
                Label::new(format!(
                    "{} · {missing}",
                    label("Files without a connected server")
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            );
        }
        let incomplete = scan
            .summaries
            .values()
            .filter(|batch| batch.incomplete())
            .count();
        if incomplete > 0 {
            panel = panel.child(
                Label::new(format!(
                    "{} · {}",
                    label("Workspace diagnostics incomplete"),
                    incomplete
                ))
                .size(LabelSize::Small)
                .color(Color::Warning),
            );
        }
        if confirming {
            panel = panel.child(
                h_flex()
                    .px_2()
                    .gap_2()
                    .child(
                        Label::new(label("Fix All may change other rules in these files"))
                            .color(Color::Warning),
                    )
                    .child(
                        Button::new("cancel-fix", label("Cancel")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.scan.confirm = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
        } else if scan.fixing {
            panel =
                panel.child(Label::new(label("Waiting for language servers")).color(Color::Muted));
        }
        if let Some(count) = scan.changed {
            panel = panel.child(Label::new(if count == 0 {
                label("No changes returned by language servers").to_owned()
            } else {
                format!("{}  {count}", label("Changed files"))
            }));
        }
        if let Some(error) = scan.failures.first() {
            panel = panel.child(
                Label::new(format!(
                    "{} ({}) · {error}",
                    label("Inspection failures"),
                    scan.failures.len()
                ))
                .truncate()
                .color(Color::Error),
            );
        }
        panel
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar)
                    .child(div().h_full().flex_1().min_w_0().child(body)),
            )
            .into_any_element()
    }
}

fn diagnostic_count(buffer: &Buffer) -> usize {
    buffer
        .buffer_diagnostics(None)
        .into_iter()
        .filter(|entry| {
            entry.diagnostic.is_primary
                && entry.diagnostic.severity <= lsp::DiagnosticSeverity::WARNING
        })
        .count()
}

fn is_fix_all(action: &project::CodeAction) -> bool {
    let project::LspAction::Action(action) = &action.lsp_action else {
        return false;
    };
    action.disabled.is_none()
        && action.command.is_none()
        && action.kind.as_ref().is_some_and(|kind| {
            kind.as_str() == "source.fixAll" || kind.as_str().starts_with("source.fixAll.")
        })
}

fn single_file_edit(edit: &lsp::WorkspaceEdit, path: &std::path::Path) -> bool {
    let same = |uri: &lsp::Uri| uri.to_file_path().is_ok_and(|target| target == path);
    let valid = |change: &lsp::TextDocumentEdit| {
        same(&change.text_document.uri) && !change.edits.is_empty()
    };
    match (&edit.changes, &edit.document_changes) {
        (Some(changes), None) => {
            changes.len() == 1
                && changes
                    .iter()
                    .all(|(uri, edits)| same(uri) && !edits.is_empty())
        }
        (None, Some(lsp::DocumentChanges::Edits(edits))) => {
            edits.len() == 1 && edits.iter().all(valid)
        }
        (None, Some(lsp::DocumentChanges::Operations(ops))) => {
            matches!(ops.as_slice(),[lsp::DocumentChangeOperation::Edit(change)] if valid(change))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn incomplete_pages_are_replaced_independently_on_retry() -> anyhow::Result<()> {
        let path: ProjectPath = (
            project::WorktreeId::from_usize(1),
            util::rel_path::RelPath::from_unix_str("src/main.rs")?.into_arc(),
        )
            .into();
        let mut scan = Scan {
            started: true,
            ..Default::default()
        };
        scan.paths = vec![path; PAGE + 1];
        scan.results = vec![FileResult::Reported(0); PAGE + 1];
        *scan
            .results
            .first_mut()
            .ok_or_else(|| anyhow::anyhow!("missing file"))? = FileResult::Waiting;
        scan.finish_page(0, false);
        assert_eq!(scan.empty_label(), "Workspace diagnostics incomplete");
        scan.offset = PAGE;
        *scan
            .results
            .last_mut()
            .ok_or_else(|| anyhow::anyhow!("missing file"))? = FileResult::Missing;
        scan.finish_page(PAGE, false);
        assert_eq!(
            scan.summaries
                .values()
                .filter(|page| page.incomplete())
                .count(),
            2
        );
        let server = lsp::LanguageServerId(8);
        if let Some(page) = scan.summaries.get_mut(&0) {
            page.pending.push(server);
        }
        scan.report(0, 3);
        assert!(scan.summaries.get(&0).is_some_and(Batch::incomplete));
        assert!(scan.diagnostics_finished(server, false));
        assert!(!scan.summaries.get(&0).is_some_and(Batch::incomplete));
        scan.report(0, 2);
        assert_eq!(scan.summaries.get(&0).map(|page| page.count), Some(2));
        assert_eq!(scan.empty_label(), "Workspace diagnostics incomplete");
        scan.report(PAGE, 0);
        assert_eq!(scan.empty_label(), "No errors or warnings reported");
        scan.finish_page(0, true);
        scan.report(0, 0);
        assert!(scan.summaries.get(&0).is_some_and(Batch::incomplete));
        scan.finish_page(0, false);
        assert!(scan.summaries.values().all(|page| !page.incomplete()));
        assert_eq!(scan.summaries.len(), 2);
        Ok(())
    }

    #[test]
    fn rejects_edits_outside_the_selected_file_and_resource_operations() -> anyhow::Result<()> {
        let path = std::env::temp_dir().join("selected.rs");
        let other = path.with_file_name("other.rs");
        let uri =
            lsp::Uri::from_file_path(&path).map_err(|_| anyhow::anyhow!("invalid test path"))?;
        let edit = json!({"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"a"});
        let changes: lsp::WorkspaceEdit =
            serde_json::from_value(json!({"changes":{(uri.as_str()):[edit]}}))?;
        assert!(single_file_edit(&changes, &path));
        assert!(!single_file_edit(&changes, &other));
        let text_edit = json!({"textDocument":{"uri":uri,"version":null},"edits":[edit]});
        let document: lsp::WorkspaceEdit =
            serde_json::from_value(json!({"documentChanges":[text_edit]}))?;
        assert!(single_file_edit(&document, &path));
        assert!(!single_file_edit(&document, &other));
        let operation: lsp::WorkspaceEdit = serde_json::from_value(
            json!({"documentChanges":[text_edit,{"kind":"delete","uri":uri}]}),
        )?;
        assert!(!single_file_edit(&operation, &path));
        assert!(!single_file_edit(&lsp::WorkspaceEdit::default(), &path));
        Ok(())
    }

    #[test]
    fn comparison_waits_for_scan_and_keeps_distinct_clippy_messages() -> anyhow::Result<()> {
        let category = (
            "Rust".to_string(),
            "clippy".to_string(),
            "unused".to_string(),
        );
        let mut scan = Scan {
            started: true,
            category: Some(category.clone()),
            task: Some(Task::ready(())),
            ..Default::default()
        };
        assert!(!scan.ready_for_comparison());
        scan.task = None;
        scan.interrupted = true;
        assert!(!scan.ready_for_comparison());
        scan.interrupted = false;
        assert!(scan.ready_for_comparison());
        let mut groups = Groups::default();
        for (tree, end, detail) in [(1, 5, "a"), (1, 5, "b"), (1, 8, "a"), (2, 5, "a")] {
            let path: ProjectPath = (
                project::WorktreeId::from_usize(tree),
                util::rel_path::RelPath::from_unix_str("src/lib.rs")?.into_arc(),
            )
                .into();
            groups.0.entry(category.clone()).or_default().push(Problem {
                build: None,
                target: Some((path, 4, 2)),
                warning: true,
                source: "LSP",
                message: format!("unused\n{detail}"),
                diagnostic: Some(workspace::ferron::ProblemDiagnostic {
                    provider: category.1.clone(),
                    code: Some(category.2.clone()),
                    end: (4, end),
                }),
            });
        }
        assert_eq!(groups.rows(&mut scan).len(), 4);
        groups.0.clear();
        assert!(groups.rows(&mut scan).is_empty());
        assert!(!groups.contains(&category));
        assert!(scan.selected_category().is_none());
        Ok(())
    }

    #[test]
    fn categories_filter_and_reset_when_diagnostics_disappear() {
        let key = ("Rust".into(), "rustc".into(), "unused".into());
        let other = ("Rust".into(), "clippy".into(), "unused".into());
        let mut scan = Scan {
            category: Some(key.clone()),
            ..Default::default()
        };
        let mut groups = Groups::default();
        for category in [key.clone(), other] {
            groups.0.insert(
                category.clone(),
                vec![Problem {
                    build: None,
                    diagnostic: None,
                    source: "LSP",
                    message: category.1,
                    warning: true,
                    target: None,
                }],
            );
        }
        let rows = groups.rows(&mut scan);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.first().map(|row| row.message.as_str()), Some("rustc"));
        groups.0.remove(&key);
        let rows = groups.rows(&mut scan);
        assert_eq!(rows.first().map(|row| row.message.as_str()), Some("clippy"));
        assert!(scan.category.is_none());
    }
}

fn document_edit(edit: &lsp::WorkspaceEdit) -> Option<&lsp::TextDocumentEdit> {
    match &edit.document_changes {
        Some(lsp::DocumentChanges::Edits(edits)) => edits.first(),
        Some(lsp::DocumentChanges::Operations(operations)) => match operations.first() {
            Some(lsp::DocumentChangeOperation::Edit(edit)) => Some(edit),
            _ => None,
        },
        _ => None,
    }
}

fn plain_edits(edit: &lsp::WorkspaceEdit) -> anyhow::Result<Vec<lsp::TextEdit>> {
    if let Some(changes) = &edit.changes {
        return Ok(changes.values().flatten().cloned().collect());
    }
    let document = document_edit(edit).ok_or_else(|| anyhow::anyhow!("Missing text edit"))?;
    document
        .edits
        .iter()
        .map(|edit| match edit {
            lsp::Edit::Plain(edit) => Ok(edit.clone()),
            lsp::Edit::Annotated(edit) => Ok(edit.text_edit.clone()),
            lsp::Edit::Snippet(_) => anyhow::bail!("Cannot preview snippet edits"),
        })
        .collect()
}
