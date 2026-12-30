mod inspect_code;
mod inspections;

use super::*;
use gpui::{Action, EventEmitter, FocusHandle, Focusable, Pixels};
use workspace::dock::{DockPosition, Panel, PanelEvent};

gpui::actions!(ferron, [ToggleProblems]);
impl EventEmitter<PanelEvent> for ProblemsPanel {}
impl Panel for ProblemsPanel {
    fn persistent_name() -> &'static str {
        "Problems"
    }
    fn panel_key() -> &'static str {
        "FerronProblems"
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
        Some(IconName::Warning)
    }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Problems")
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleProblems)
    }
    fn activation_priority(&self) -> u32 {
        10
    }
}
struct ProblemBaseline {
    task: String,
    run: u32,
    root: std::path::PathBuf,
    pending: BTreeSet<(ProjectPath, usize, Option<String>)>,
    checkout_current: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    received: Vec<(
        (ProjectPath, usize, Option<String>),
        Option<(text::BufferId, clock::Global)>,
    )>,
    previous: std::collections::HashSet<Problem>,
    pairs: std::collections::HashMap<Problem, Problem>,
    pending_build: BTreeSet<(project::WorktreeId, workspace::ferron::BuildOrigin)>,
    group: Option<(String, Option<String>)>,
    filter: &'static str,
    category: Option<(String, String, String)>,
    files: BTreeSet<ProjectPath>,
    rows: std::collections::HashSet<Problem>,
    warnings: bool,
}
fn map_module(row: &mut Problem, prefix: &str) {
    if let Some(origin) = row.build.as_mut().filter(|_| !prefix.is_empty()) {
        origin.module = if origin.module.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix}/{}", origin.module)
        };
    }
}

impl ProblemBaseline {
    fn relevant(&self, row: &Problem) -> bool {
        row.target.as_ref().is_some_and(|(path, ..)| {
            self.rows.iter().any(|sent| {
                sent.target.as_ref().is_some_and(|(file, ..)| file == path)
                    && ((row.build.is_some() && row.build == sent.build)
                        || (row.diagnostic.is_some() && sent.diagnostic.is_some()))
            })
        })
    }

    fn current(&self, rows: &[Problem]) -> std::collections::HashSet<Problem> {
        let mut current = rows
            .iter()
            .filter(|row| self.relevant(row))
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let mut result = std::collections::HashSet::new();
        // Only a selected visual pair represents one issue. Other rows retain their raw identity.
        for (selected, build) in &self.pairs {
            let mut diagnostic = selected.clone();
            diagnostic.source = "LSP";
            diagnostic.build = None;
            let has_diagnostic = current.remove(&diagnostic);
            let has_build = current.remove(build);
            match (has_diagnostic, has_build) {
                (true, true) => {
                    result.insert(selected.clone());
                }
                (true, false) => {
                    result.insert(diagnostic);
                }
                (false, true) => {
                    result.insert(build.clone());
                }
                (false, false) => {}
            }
        }
        result.extend(current.into_iter().filter(|row| self.includes(row)));
        result
    }

    fn includes(&self, row: &Problem) -> bool {
        let Some((path, ..)) = &row.target else {
            return false;
        };
        if !self.files.contains(path) {
            return false;
        }
        self.category.as_ref().is_none_or(|(_, provider, code)| {
            row.diagnostic.as_ref().is_some_and(|detail| {
                detail.provider == *provider && detail.code.as_deref().unwrap_or_default() == code
            })
        }) && self.group.as_ref().is_none_or(|(provider, code)| {
            row.diagnostic
                .as_ref()
                .is_some_and(|detail| detail.provider == *provider && detail.code == *code)
        }) && (self.rows.contains(row) || !self.previous.contains(row))
    }
}

struct ProblemsPanel {
    inspection_language: Option<String>,
    scan: inspect_code::Scan,
    manager: Option<inspections::Manager>,
    inspection_folder: Option<String>,
    detected: BTreeSet<(Option<String>, String, String, String)>,
    builds: Vec<Problem>,
    rows: Vec<Problem>,
    selected: Option<Problem>,
    baselines: Vec<ProblemBaseline>,
    waiting: Vec<workspace::ferron::HubComparison>,
    marked: std::collections::HashSet<Problem>,
    filter: &'static str,
    scroll: gpui::UniformListScrollHandle,
    focus: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    view: Option<Entity<ProjectDiagnosticsEditor>>,
}
impl Focusable for ProblemsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
pub fn install(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    inspections::init(cx);
    let handle = cx.weak_entity();
    let owner = cx.entity();
    let panel = cx.new(|cx| {
        cx.subscribe(
            &owner,
            |this: &mut ProblemsPanel, _, event: &BuildProblems, cx| {
                this.builds = event.0.clone();
                if let Some(completed) = &event.1 {
                    for saved in &mut this.baselines {
                        saved.pending_build.remove(completed);
                    }
                }
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            &owner,
            |this: &mut ProblemsPanel, _, event: &workspace::ferron::HubComparison, cx| {
                this.waiting.push(workspace::ferron::HubComparison {
                    checkout_current: event.checkout_current.clone(),
                    task: event.task.clone(),
                    run: event.run,
                    root: event.root.clone(),
                    problems: event.problems.clone(),
                });
                this.attach_comparisons(cx);
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            &workspace.project().read(cx).lsp_store(),
            |this: &mut ProblemsPanel,
             store,
             event: &project::lsp_store::DiagnosticPublication,
             cx| {
                let status = store
                    .read(cx)
                    .language_server_statuses()
                    .find(|(id, _)| *id == event.server)
                    .map(|(_, status)| status);
                let snapshot =
                    this.project
                        .read(cx)
                        .get_open_buffer(&event.path, cx)
                        .map(|buffer| {
                            let buffer = buffer.read(cx);
                            (buffer.remote_id(), buffer.version())
                        });
                this.baselines.retain(|saved| {
                    !saved.files.contains(&event.path) || (saved.checkout_current)()
                });
                for saved in &mut this.baselines {
                    if !event.current {
                        saved.received.retain(|(item, _)| {
                            if item.0 == event.path && item.1 == event.server.0 {
                                saved.pending.insert(item.clone());
                                return false;
                            }
                            true
                        });
                        continue;
                    }
                    saved.pending.retain(|(path, original, name)| {
                        if *path != event.path {
                            return true;
                        }
                        let matches = match name {
                            Some(name) => status.is_some_and(|current| {
                                current.name.0.as_ref() == name.as_str()
                                    && current.worktree == Some(path.worktree_id)
                            }),
                            None => *original == event.server.0,
                        };
                        if matches {
                            saved.received.push((
                                (path.clone(), event.server.0, name.clone()),
                                snapshot.clone(),
                            ));
                        }
                        !matches
                    });
                }
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            workspace.project(),
            |this: &mut ProblemsPanel, project, event: &project::Event, cx| {
                if !this.waiting.is_empty() {
                    this.attach_comparisons(cx);
                    cx.notify();
                }
                if matches!(
                    event,
                    project::Event::BufferEdited { .. } | project::Event::LanguageServerRemoved(_)
                ) {
                    for saved in &mut this.baselines {
                        saved.received.retain(|(item, original)| {
                            let invalid = match event {
                                project::Event::LanguageServerRemoved(server) => item.1 == server.0,
                                _ => original.as_ref().is_some_and(|before| {
                                    project.read(cx).get_open_buffer(&item.0, cx).is_none_or(
                                        |buffer| {
                                            let current = buffer.read(cx);
                                            current.remote_id() != before.0
                                                || current.version() != before.1
                                        },
                                    )
                                }),
                            };
                            if invalid {
                                saved.pending.insert(item.clone());
                            }
                            !invalid
                        });
                    }
                    cx.notify();
                }
                if let project::Event::DiskBasedDiagnosticsFinished { language_server_id }
                | project::Event::LanguageServerRemoved(language_server_id) = event
                    && this.scan.diagnostics_finished(
                        *language_server_id,
                        matches!(event, project::Event::LanguageServerRemoved(_)),
                    )
                {
                    cx.notify();
                }
                if let project::Event::DiagnosticsUpdated { paths, .. } = event {
                    cx.notify();
                    let project = project.read(cx);
                    let before = this.detected.len();
                    for path in paths {
                        this.scan.diagnostics_updated(path, project, cx);
                        if this.detected.len() >= 1500 {
                            continue;
                        }
                        let Some(buffer) = project.get_open_buffer(path, cx) else {
                            continue;
                        };
                        let snapshot = buffer.read(cx).snapshot();
                        let Some(language) = snapshot.language() else {
                            continue;
                        };
                        let language = language.name().to_string();
                        let folder = language::DiagnosticPresentation::local_root(&snapshot, cx);
                        for entry in snapshot.diagnostics_in_range::<_, Point>(
                            Point::zero()..snapshot.max_point(),
                            false,
                        ) {
                            let diagnostic = &entry.diagnostic;
                            if !diagnostic.is_primary
                                || diagnostic.severity > lsp::DiagnosticSeverity::WARNING
                            {
                                continue;
                            }
                            if let Some(code) = diagnostic.code.as_ref() {
                                let source = diagnostic.source.as_deref().unwrap_or("LSP");
                                let code = code.to_string();
                                if !code.is_empty() && code.len() <= 256 && source.len() <= 128 {
                                    this.detected.insert((
                                        folder.clone(),
                                        language.clone(),
                                        source.to_owned(),
                                        code,
                                    ));
                                }
                            }
                            if this.detected.len() >= 1500 {
                                break;
                            }
                        }
                    }
                    if before != this.detected.len() || this.filter == "Inspect Code" {
                        cx.notify();
                    }
                }
            },
        )
        .detach();
        ProblemsPanel {
            inspection_language: None,
            scan: Default::default(),
            manager: None,
            inspection_folder: None,
            detected: Default::default(),
            builds: vec![],
            rows: vec![],
            selected: None,
            baselines: Vec::new(),
            waiting: Vec::new(),
            marked: Default::default(),
            filter: "All",
            scroll: Default::default(),
            focus: cx.focus_handle(),
            workspace: handle,
            project: workspace.project().clone(),
            view: None,
        }
    });
    workspace.add_panel(panel, window, cx);
    workspace.register_action(|workspace, _: &ToggleProblems, window, cx| {
        workspace.toggle_panel_focus::<ProblemsPanel>(window, cx);
    });
}
impl ProblemsPanel {
    fn attach_comparisons(&mut self, cx: &App) {
        let project = self.project.read(cx);
        for event in std::mem::take(&mut self.waiting) {
            if !(event.checkout_current)() {
                continue;
            }
            let Some(root) = project.project_path_for_absolute_path(&event.root, cx) else {
                self.waiting.push(event);
                continue;
            };
            let tree = root.worktree_id;
            let mut scopes: Vec<ProblemBaseline> = Vec::new();
            for source in event.problems {
                let mut row = source.row;
                row.warning = source.original_warning.unwrap_or(row.warning);
                map_module(&mut row, root.path.as_unix_str());
                let Some((path, ..)) = &mut row.target else {
                    continue;
                };
                let original_tree = path.worktree_id;

                let relative = path.path.clone();
                path.worktree_id = tree;
                path.path = root.path.join(&relative).into();
                let position = scopes.iter().position(|saved| {
                    saved.filter == source.filter
                        && saved.group == source.group
                        && saved.category == source.category
                        && saved.warnings == source.warnings
                });
                let scope = match position.and_then(|index| scopes.get_mut(index)) {
                    Some(scope) => scope,
                    None => {
                        scopes.push(ProblemBaseline {
                            checkout_current: event.checkout_current.clone(),
                            task: event.task.clone(),
                            run: event.run,
                            root: event.root.clone(),
                            filter: source.filter,
                            category: source.category,
                            warnings: source.warnings,
                            pending: Default::default(),
                            pending_build: Default::default(),
                            received: Vec::new(),
                            group: source.group.clone(),
                            previous: Default::default(),
                            pairs: Default::default(),
                            rows: Default::default(),
                            files: Default::default(),
                        });
                        let Some(scope) = scopes.last_mut() else {
                            continue;
                        };
                        scope
                    }
                };
                if let Some(server) = source.server {
                    let server_name = source.server_name;
                    scope.pending.insert((path.clone(), server, server_name));
                }
                if let Some(origin) = row.build.as_ref() {
                    scope.pending_build.insert((tree, origin.clone()));
                }
                if scope.files.insert(path.clone()) {
                    for mut prior in source.previous.iter().cloned() {
                        if let Some((old, ..)) = &mut prior.target
                            && old.worktree_id == original_tree
                            && old.path == relative
                        {
                            *old = path.clone();
                            map_module(&mut prior, root.path.as_unix_str());
                            scope.previous.insert(prior);
                        }
                    }
                }
                if let Some(mut build) = source.merged_build {
                    build.target.clone_from(&row.target);
                    build.build.clone_from(&row.build);
                    scope.pairs.insert(row.clone(), build);
                }
                scope.rows.insert(row);
            }
            self.baselines.extend(scopes);
        }
    }
}
impl Render for ProblemsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self
            .view
            .get_or_insert_with(|| {
                let warnings = cx
                    .try_global::<IncludeWarnings>()
                    .map(|setting| setting.0)
                    .unwrap_or_else(|| {
                        ProjectSettings::get_global(cx).diagnostics.include_warnings
                    });
                let view = cx.new(|cx| {
                    ProjectDiagnosticsEditor::new(
                        warnings,
                        self.project.clone(),
                        self.workspace.clone(),
                        window,
                        cx,
                    )
                });
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                view
            })
            .clone();
        let mut groups = inspect_code::Groups::default();
        let mut report = inspections::Report::default();
        let folder = (self.filter == "Inspections")
            .then(|| self.inspection_root(cx))
            .flatten();
        let diagnostics = view.read(cx);
        let mut rows = self.builds.clone();
        let hub_enabled = workspace::ferron::hub_enabled(cx);
        let mut comparison_rows = (hub_enabled || !self.baselines.is_empty()).then(|| rows.clone());
        let mut servers = std::collections::HashMap::new();
        let server_names = self
            .project
            .read(cx)
            .lsp_store()
            .read(cx)
            .language_server_statuses()
            .map(|(id, status)| (id.0, status.name.0.to_string()))
            .collect::<std::collections::HashMap<_, _>>();

        let project = self.project.read(cx);
        for path in project
            .diagnostic_summaries(false, cx)
            .map(|(path, _, _)| path)
            .chain(
                self.baselines
                    .iter()
                    .flat_map(|saved| saved.files.iter().cloned()),
            )
            .unique()
        {
            let Some(buffer) = project.get_open_buffer(&path, cx) else {
                continue;
            };
            let snapshot = buffer.read(cx).snapshot();
            let language = snapshot
                .language()
                .map(|language| language.name().to_string())
                .unwrap_or_else(|| "LSP".to_owned());
            let root = language::DiagnosticPresentation::local_root(&snapshot, cx);
            let collect = self.filter == "Inspections" && (folder.is_none() || folder == root);
            for (server, raw) in snapshot.diagnostic_entries_in_range_with_server_id(
                Point::zero()..snapshot.max_point(),
                false,
            ) {
                let entry: language::DiagnosticEntryRef<'_, Point> = raw.resolve(&snapshot);
                let diagnostic = &entry.diagnostic;
                if !diagnostic.is_primary || diagnostic.severity > lsp::DiagnosticSeverity::WARNING
                {
                    continue;
                }
                let point = entry.range.start;
                let mut problem = Problem {
                    build: None,
                    source: "LSP",
                    message: diagnostic.message.to_string(),
                    diagnostic: Some(workspace::ferron::ProblemDiagnostic {
                        provider: diagnostic.source.as_deref().unwrap_or("LSP").to_owned(),
                        code: diagnostic.code.as_ref().map(ToString::to_string),
                        end: (entry.range.end.row, entry.range.end.column),
                    }),
                    warning: diagnostic.severity == lsp::DiagnosticSeverity::WARNING,
                    target: Some((path.clone(), point.row, point.column)),
                };
                if let Some(raw) = &mut comparison_rows {
                    raw.push(problem.clone());
                }
                let Some(warning) = report.add(&language, diagnostic, collect, root.as_deref(), cx)
                else {
                    continue;
                };
                problem.warning = warning;
                let identity = (
                    server.0,
                    diagnostic.severity == lsp::DiagnosticSeverity::WARNING,
                );
                servers.insert(problem.clone(), identity);
                let mut merged = problem.clone();
                merged.source = "LSP + Build";
                servers.insert(merged, identity);
                if self.filter == "Inspect Code"
                    && self.scan.includes(&path)
                    && (!warning || diagnostics.include_warnings)
                {
                    groups.add(&language, diagnostic, problem.clone());
                }
                rows.push(problem);
            }
        }
        rows.retain(|row| !row.warning || diagnostics.include_warnings);
        rows.sort_unstable_by(|a, b| {
            (a.warning, &a.target, a.source, &a.message)
                .cmp(&(b.warning, &b.target, b.source, &b.message))
        });
        rows.dedup();
        if let Some(raw) = &mut comparison_rows {
            raw.sort_by(|left, right| {
                (left.warning, &left.target, left.source, &left.message).cmp(&(
                    right.warning,
                    &right.target,
                    right.source,
                    &right.message,
                ))
            });
            raw.dedup();
        }
        let mut pairs = std::collections::HashMap::new();
        let combined = combine_with_origins(&rows, |merged, build| {
            if hub_enabled {
                pairs.insert(merged.clone(), build);
            }
        });
        let mut toolbar = h_flex()
            .flex_wrap()
            .gap_1()
            .p_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant);
        for source in ["All", "LSP", "Build", "Tests", "Preview", "Inspections"] {
            let count = if source == "All" {
                combined.len()
            } else {
                rows.iter().filter(|row| source == row.source).count()
            };
            let title = UiLanguage::label(cx, source);
            let label = if source == "Inspections" && report.hidden > 0 {
                format!(
                    "{} · {} {}",
                    title,
                    UiLanguage::label(cx, "Hidden by profile"),
                    report.hidden
                )
            } else if matches!(source, "Preview" | "Inspections") {
                title.to_string()
            } else {
                format!("{title}  {count}")
            };
            toolbar = toolbar.child(
                Button::new(source, label)
                    .toggle_state(self.filter == source)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.scan.confirm = None;
                        this.filter = source;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    })),
            );
        }
        if self.filter == "Inspect Code" {
            rows = groups.rows(&mut self.scan);
        } else if self.filter == "All" {
            rows = combined;
        } else {
            rows.retain(|row| self.filter == row.source);
        }
        self.rows = rows;
        if hub_enabled && !matches!(self.filter, "Inspections" | "Preview") {
            let mut previous = std::collections::HashMap::<_, Vec<Problem>>::new();
            for row in comparison_rows.iter().flatten() {
                if let Some((path, ..)) = &row.target {
                    previous
                        .entry(path.worktree_id)
                        .or_default()
                        .push(row.clone());
                }
            }
            let previous = std::sync::Arc::new(
                previous
                    .into_iter()
                    .map(|(tree, rows)| (tree, std::sync::Arc::new(rows)))
                    .collect::<std::collections::HashMap<_, _>>(),
            );
            let language = UiLanguage::current(cx);
            let russian = matches!(language, UiLanguage::Russian);
            let selected = self.selected.as_ref().filter(|row| self.rows.contains(row));
            let warnings = diagnostics.include_warnings;
            let pairs = std::sync::Arc::new(pairs);
            let servers = std::sync::Arc::new(servers);
            let server_names = std::sync::Arc::new(server_names);
            let add = |id: &'static str, label: &'static str, rows: Vec<Problem>| {
                let sources = rows
                    .into_iter()
                    .filter(|row| row.target.is_some())
                    .collect::<Vec<_>>();
                let servers = servers.clone();
                let names = server_names.clone();
                let previous = previous.clone();
                let pairs = pairs.clone();
                Button::new(id, label)
                    .disabled(sources.is_empty())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let sources = sources
                            .iter()
                            .map(|row| {
                                let mut key = row.clone();
                                key.build = None;
                                let identity = servers.get(&key);
                                workspace::ferron::HubProblem {
                                    group: row
                                        .diagnostic
                                        .as_ref()
                                        .filter(|_| id == "hub-code")
                                        .map(|detail| {
                                            (detail.provider.clone(), detail.code.clone())
                                        }),
                                    server: identity.map(|entry| entry.0),
                                    original_warning: identity.map(|entry| entry.1),
                                    merged_build: pairs.get(row).cloned(),
                                    server_name: identity
                                        .and_then(|entry| names.get(&entry.0))
                                        .cloned(),
                                    previous: row
                                        .target
                                        .as_ref()
                                        .and_then(|(path, ..)| previous.get(&path.worktree_id))
                                        .cloned()
                                        .unwrap_or_default(),
                                    row: row.clone(),
                                    filter: this.filter,
                                    warnings,
                                    category: (this.filter == "Inspect Code")
                                        .then(|| this.scan.selected_category())
                                        .flatten(),
                                }
                            })
                            .collect::<Vec<_>>();
                        window.dispatch_action(
                            Box::new(workspace::ferron::HubSources::Problems(sources)),
                            cx,
                        );
                    }))
            };
            if let Some(row) = selected
                && let Some((path, _, _)) = &row.target
            {
                let marked = row.clone();
                toolbar = toolbar.child(
                    Button::new("mark-problem", if russian { "Отметить" } else { "Mark" })
                        .toggle_state(self.marked.contains(row))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.marked.remove(&marked) {
                                this.marked.insert(marked.clone());
                            }
                            cx.notify();
                        })),
                );
                toolbar = toolbar
                    .child(add(
                        "hub-problem",
                        if russian {
                            "Hub · ошибка"
                        } else {
                            "Hub · issue"
                        },
                        vec![row.clone()],
                    ))
                    .child(add(
                        "hub-file",
                        if russian {
                            "Hub · файл"
                        } else {
                            "Hub · file"
                        },
                        self.rows
                            .iter()
                            .filter(|other| {
                                other
                                    .target
                                    .as_ref()
                                    .is_some_and(|(file, _, _)| file == path)
                            })
                            .cloned()
                            .collect(),
                    ));
                if let Some(detail) = &row.diagnostic
                    && detail.code.is_some()
                {
                    toolbar = toolbar.child(add(
                        "hub-code",
                        if russian {
                            "Hub · тип"
                        } else {
                            "Hub · type"
                        },
                        self.rows
                            .iter()
                            .filter(|other| {
                                other.target.as_ref().is_some_and(|(other_path, ..)| {
                                    other_path.worktree_id == path.worktree_id
                                }) && other.diagnostic.as_ref().is_some_and(|candidate| {
                                    candidate.provider == detail.provider
                                        && candidate.code == detail.code
                                })
                            })
                            .cloned()
                            .collect(),
                    ));
                }
            }
            if self.filter == "Inspect Code" {
                toolbar = toolbar.child(add(
                    "hub-results",
                    if russian {
                        "Hub · результаты фильтра"
                    } else {
                        "Hub · filtered results"
                    },
                    self.rows.clone(),
                ));
            }
            let marked = self
                .rows
                .iter()
                .filter(|row| self.marked.contains(*row))
                .cloned()
                .collect::<Vec<_>>();
            if !marked.is_empty() {
                toolbar = toolbar.child(add(
                    "hub-marked",
                    if russian {
                        "Hub · отмеченные"
                    } else {
                        "Hub · marked"
                    },
                    marked,
                ));
            }
            for waiting in &self.waiting {
                let text = if russian {
                    "Откройте копию в этом окне для сравнения"
                } else {
                    "Open this copy in this window to compare"
                };
                toolbar = toolbar.child(Label::new(format!(
                    "#{} · {} · {text} · {}",
                    waiting.task,
                    waiting.run,
                    waiting.root.display()
                )));
            }
            for saved in &self.baselines {
                if saved.filter == self.filter
                    && saved.warnings == warnings
                    && saved.files.iter().all(|path| {
                        project
                            .absolute_path(path, cx)
                            .is_some_and(|file| file.starts_with(&saved.root))
                    })
                    && (self.filter != "Inspect Code"
                        || (self.scan.ready_for_comparison()
                            && (self.scan.selected_category() == saved.category
                                || self.scan.selected_category().is_none()
                                    && saved
                                        .category
                                        .as_ref()
                                        .is_some_and(|category| !groups.contains(category)))
                            && saved.files.iter().all(|path| self.scan.includes(path))))
                    && saved
                        .files
                        .iter()
                        .all(|path| project.get_open_buffer(path, cx).is_some())
                {
                    let caption =
                        format!("#{} · {} · {}", saved.task, saved.run, saved.root.display());
                    if !saved.pending.is_empty() || !saved.pending_build.is_empty() {
                        toolbar = toolbar.child(Label::new(format!(
                            "{caption} · {}",
                            if russian {
                                "Ожидание свежих данных"
                            } else {
                                "Waiting for fresh results"
                            }
                        )));
                    } else {
                        let baseline = &saved.rows;
                        let current = saved.current(comparison_rows.as_deref().unwrap_or_default());
                        let counts = format!(
                            "−{} / ={} / +{}",
                            baseline.difference(&current).count(),
                            baseline.intersection(&current).count(),
                            current.difference(baseline).count()
                        );
                        toolbar = toolbar.child(Label::new(format!("{caption} · {counts}")));
                        for (symbol, rows) in [
                            ("−", baseline.difference(&current).collect::<Vec<_>>()),
                            ("=", baseline.intersection(&current).collect()),
                            ("+", current.difference(baseline).collect()),
                        ] {
                            for row in rows {
                                if let Some((path, line, column)) = &row.target {
                                    toolbar = toolbar.child(Label::new(format!(
                                        "{symbol} {}:{}:{} · {}",
                                        path.path.as_unix_str(),
                                        line + 1,
                                        column + 1,
                                        row.message
                                    )));
                                }
                            }
                        }
                    }
                }
            }
        }
        let warnings = view.clone();
        let refresh = view.clone();
        if self.filter == "Inspections" {
            toolbar = toolbar.child(self.manager_button(cx));
        }
        toolbar = toolbar.child(
            Button::new("inspect-code", UiLanguage::label(cx, "Inspect Code"))
                .toggle_state(self.filter == "Inspect Code")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.filter = "Inspect Code";
                    window.focus(&this.focus, cx);
                    cx.notify();
                })),
        );
        toolbar = toolbar.child(div().flex_1()).child(
            Button::new("warnings", UiLanguage::label(cx, "Warnings"))
                .toggle_state(diagnostics.include_warnings)
                .on_click(move |_, window, cx| {
                    warnings.update(cx, |view, cx| {
                        view.toggle_warnings(&ToggleWarnings, window, cx)
                    })
                }),
        );
        for (id, icon, reverse) in [
            ("previous", IconName::ArrowUp, true),
            ("next", IconName::ArrowDown, false),
        ] {
            toolbar = toolbar.child(
                IconButton::new(id, icon)
                    .disabled(self.rows.is_empty())
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.step(reverse, window, cx)),
                    ),
            );
        }
        toolbar = toolbar.child(IconButton::new("refresh", IconName::ArrowCircle).on_click(
            cx.listener(move |this, _, window, cx| {
                if this.filter == "Inspect Code" {
                    this.start_scan(None, cx)
                } else {
                    refresh.update(cx, |view, cx| view.refresh(window, cx))
                }
            }),
        ));
        let body = if self.filter == "Inspections" {
            self.inspections(report, cx)
        } else if self.filter == "Preview" {
            if self.focus.is_focused(window) {
                window.focus(&view.focus_handle(cx), cx);
            }
            view.into_any_element()
        } else if self.rows.is_empty() {
            v_flex()
                .size_full()
                .justify_center()
                .items_center()
                .child(
                    Label::new(UiLanguage::label(
                        cx,
                        if self.filter == "Inspect Code" {
                            self.scan.empty_label()
                        } else if report.hidden > 0 && matches!(self.filter, "All" | "LSP") {
                            "No visible problems under this profile"
                        } else {
                            "No problems found"
                        },
                    ))
                    .color(Color::Muted),
                )
                .into_any_element()
        } else {
            gpui::uniform_list(
                "problems-list",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|index| {
                            let row = this.rows.get(index)?;
                            let colors = cx.theme().colors();
                            Some(
                                h_flex()
                                    .id(("problem", index))
                                    .w_full()
                                    .h(px(27.))
                                    .px_2()
                                    .gap_2()
                                    .when(this.marked.contains(row), |el| el.child(Label::new("✓")))
                                    .when(this.selected.as_ref() == Some(row), |el| {
                                        el.bg(colors.element_selected)
                                    })
                                    .hover(|el| el.bg(colors.element_hover))
                                    .child(
                                        Icon::new(if row.warning {
                                            IconName::Warning
                                        } else {
                                            IconName::XCircle
                                        })
                                        .size(IconSize::Small)
                                        .color(
                                            if row.warning {
                                                Color::Warning
                                            } else {
                                                Color::Error
                                            },
                                        ),
                                    )
                                    .child(
                                        div().w(px(100.)).child(
                                            Label::new(UiLanguage::label(cx, row.source))
                                                .color(Color::Muted)
                                                .size(LabelSize::Small),
                                        ),
                                    )
                                    .child(div().flex_1().min_w_0().overflow_hidden().child(
                                        Label::new(row.message.clone()).single_line().truncate(),
                                    ))
                                    .when(matches!(row.source, "LSP" | "LSP + Build"), |el| {
                                        el.child(
                                            Button::new(
                                                ("quick-fix", index),
                                                UiLanguage::label(cx, "Quick Fix"),
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.jump(index, false, true, window, cx);
                                                }),
                                            ),
                                        )
                                    })
                                    .when_some(row.target.as_ref(), |el, (path, line, column)| {
                                        el.cursor_pointer().child(
                                            Label::new(format!(
                                                "{}:{}:{}",
                                                path.path.as_unix_str(),
                                                line + 1,
                                                column + 1
                                            ))
                                            .color(Color::Muted)
                                            .size(LabelSize::Small),
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.jump(index, false, false, window, cx)
                                    })),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };
        let body = if self.filter == "Inspect Code" {
            self.inspect_body(body, groups, cx)
        } else {
            body
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if !this.focus.is_focused(window) {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "enter" => {
                        if let Some(index) = this
                            .rows
                            .iter()
                            .position(|row| Some(row) == this.selected.as_ref())
                            .or_else(|| next_index(&this.rows, None, false))
                        {
                            this.jump(index, false, false, window, cx);
                        }
                    }
                    "down" | "up" | "f2" => this.step(
                        event.keystroke.key == "up" || event.keystroke.modifiers.shift,
                        window,
                        cx,
                    ),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(body))
    }
}
use settings::UiLanguage;
use workspace::{
    ferron::{BuildProblems, Problem},
    notifications::NotifyTaskExt,
};
impl ProblemsPanel {
    fn step(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = next_index(&self.rows, self.selected.as_ref(), reverse) else {
            return;
        };
        self.jump(index, true, false, window, cx);
    }
    fn jump(
        &mut self,
        index: usize,
        keep_focus: bool,
        quick_fix: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        self.selected = Some(row.clone());
        self.scroll
            .scroll_to_item(index, gpui::ScrollStrategy::Center);
        cx.notify();
        let Some((path, line, column)) = row.target else {
            return;
        };
        if row.source != "LSP"
            && !self
                .project
                .read(cx)
                .worktree_for_id(path.worktree_id, cx)
                .is_some_and(|tree| {
                    tree.read(cx)
                        .entry_for_path(&path.path)
                        .is_some_and(|entry| !entry.is_external && !entry.is_dir())
                })
        {
            return;
        }
        let owner = self.workspace.clone();
        let focus = self.focus.clone();
        window.defer(cx, move |window, cx| {
            owner
                .update(cx, |workspace, cx| {
                    let task = workspace.open_path(path, None, true, window, cx);
                    cx.spawn_in(window, async move |_, cx| {
                        if let Some(editor) = task.await?.downcast::<Editor>() {
                            editor.update_in(cx, |editor, window, cx| {
                                editor.go_to_singleton_buffer_point(
                                    Point { row: line, column },
                                    window,
                                    cx,
                                );
                                if quick_fix {
                                    editor.focus_handle(cx).focus(window, cx);
                                    editor.show_diagnostic_actions(window, cx);
                                } else if keep_focus {
                                    window.focus(&focus, cx);
                                }
                            })?;
                        }
                        anyhow::Ok(())
                    })
                    .detach_and_notify_err(
                        workspace.weak_handle(),
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }
}
fn next_index(rows: &[Problem], selected: Option<&Problem>, reverse: bool) -> Option<usize> {
    let current = rows.iter().position(|row| Some(row) == selected);
    (0..rows.len())
        .map(|offset| {
            if reverse {
                (current.unwrap_or(rows.len()) + rows.len() - 1 - offset) % rows.len()
            } else {
                (current.map_or(0, |index| index + 1) + offset) % rows.len()
            }
        })
        .find(|index| rows.get(*index).is_some_and(|row| row.target.is_some()))
}

#[test]
fn cycles_over_locations_and_skips_unlocated_failures() -> anyhow::Result<()> {
    let path: ProjectPath = (
        project::WorktreeId::from_usize(1),
        util::rel_path::RelPath::from_unix_str("src/main.rs")?.into_arc(),
    )
        .into();
    let problem = |line: Option<u32>| Problem {
        build: None,
        diagnostic: None,
        source: "Tests",
        message: "test".into(),
        warning: false,
        target: line.map(|line| (path.clone(), line, 0)),
    };
    let mut build = problem(Some(3));
    build.source = "Build";
    build.message = "error[E0425]: missing: detail".into();
    let mut lsp = problem(Some(3));
    lsp.source = "LSP";
    lsp.message = "missing".into();
    lsp.diagnostic = Some(workspace::ferron::ProblemDiagnostic {
        provider: "rustc".into(),
        code: Some("E0425".into()),
        end: (4, 8),
    });
    let mut second = lsp.clone();
    second.message.push_str("\ndetail");
    let mut third = lsp.clone();
    if let Some(detail) = &mut third.diagnostic {
        detail.end.1 += 1;
    }
    let merged = combined_rows(&[build.clone(), lsp.clone(), second.clone(), third.clone()]);
    assert_eq!(merged.len(), 3);
    assert_eq!(
        merged.first().and_then(|item| item.diagnostic.as_ref()),
        lsp.diagnostic.as_ref()
    );
    assert_eq!(
        std::collections::HashSet::from([lsp.clone(), second, third]).len(),
        3
    );
    lsp.message = "another error".into();
    assert_eq!(combined_rows(&[build, lsp]).len(), 2);
    let rows = [
        problem(None),
        problem(Some(3)),
        problem(None),
        problem(Some(7)),
    ];
    assert_eq!(next_index(&[], None, true), None);
    assert_eq!(next_index(&[problem(None)], None, false), None);
    assert_eq!(next_index(&rows, None, false), Some(1));
    assert_eq!(next_index(&rows, None, true), Some(3));
    assert_eq!(next_index(&rows, rows.get(1), true), Some(3));
    assert_eq!(next_index(&rows, rows.get(3), false), Some(1));
    assert_eq!(next_index(&rows, rows.get(3), true), Some(1));
    assert_eq!(next_index(&rows, Some(&problem(Some(5))), false), Some(1));
    Ok(())
}

#[cfg(test)]
fn combined_rows(rows: &[Problem]) -> Vec<Problem> {
    combine_with_origins(rows, |_, _| {})
}

fn combine_with_origins(
    rows: &[Problem],
    mut paired: impl FnMut(&Problem, Problem),
) -> Vec<Problem> {
    let mut result = Vec::new();
    for row in rows {
        if row.source == "LSP" && row.target.is_some() {
            let duplicate = result
                .iter_mut()
                .rev()
                .take_while(|candidate: &&mut Problem| {
                    candidate.target == row.target && candidate.warning == row.warning
                })
                .find(|candidate| {
                    candidate.source == "Build"
                        && (candidate.message == row.message
                            || candidate.message.split_once(": ").is_some_and(|(_, text)| {
                                text == row.message
                                    || text
                                        .strip_prefix(&row.message)
                                        .is_some_and(|suffix| suffix.starts_with(": "))
                            }))
                });
            if let Some(build) = duplicate {
                let original = std::mem::replace(build, row.clone());
                build.build.clone_from(&original.build);
                build.source = "LSP + Build";
                paired(build, original);
                continue;
            }
        }
        result.push(row.clone());
    }
    result
}

#[cfg(test)]
#[gpui::test]
async fn comparison_waits_for_matching_tree_each_module_and_server(cx: &mut gpui::TestAppContext) {
    use util::{path, rel_path::rel_path};
    use workspace::ferron::{BuildOrigin, HubComparison, HubProblem};
    crate::diagnostics_tests::init_test(cx);
    let fs = project::FakeFs::new(cx.executor());
    for root in [path!("/repo"), path!("/copy")] {
        fs.insert_tree(
            root,
            serde_json::json!({"main.rs":"", ".agent-hub-worktrees":{"3":{"main.rs":""}}}),
        )
        .await;
    }
    let project =
        project::Project::test(fs, [path!("/repo").as_ref(), path!("/copy").as_ref()], cx).await;
    let window = cx
        .add_window(|window, cx| workspace::MultiWorkspace::test_new(project.clone(), window, cx));
    let mut cx = gpui::VisualTestContext::from_window(*window, cx);
    let workspace = window
        .read_with(&cx, |view, _| view.workspace().clone())
        .expect("test workspace");
    let panel = workspace.update_in(&mut cx, |workspace, window, cx| {
        install(workspace, window, cx);
        workspace.panel::<ProblemsPanel>(cx).expect("problems")
    });
    let tree = |root: &str| {
        project.read_with(&cx, |project, cx| {
            project
                .worktrees(cx)
                .find(|tree| tree.read(cx).abs_path().as_ref() == std::path::Path::new(root))
                .expect("test tree")
                .read(cx)
                .id()
        })
    };
    let original = tree(path!("/repo"));
    let copy = tree(path!("/copy"));
    let origin = |module: &str, mode: &str| BuildOrigin {
        module: module.into(),
        system: "Cargo".into(),
        mode: mode.into(),
    };
    let problems = ["first", "second"].map(|module| HubProblem {
        group: None,
        previous: Default::default(),
        server: Some(47),
        server_name: None,
        original_warning: None,
        merged_build: None,
        filter: "All",
        category: None,
        warnings: true,
        row: Problem {
            build: Some(origin(module, "Build")),
            source: "Build",
            message: module.into(),
            warning: false,
            diagnostic: None,
            target: Some(((original, rel_path("main.rs")).into(), 0, 0)),
        },
    });
    let [mut selected, mut unrelated] = problems.clone();
    selected.server = None;
    unrelated.server = None;
    workspace.update(&mut cx, |workspace, cx| {
        workspace.publish_build_problems(
            BuildProblems(vec![selected.row.clone(), unrelated.row.clone()], None),
            cx,
        );
        assert!(workspace.hub_problem_current(&selected, cx));
        unrelated.row.message.push_str(" changed");
        workspace.publish_build_problems(
            BuildProblems(vec![selected.row.clone(), unrelated.row.clone()], None),
            cx,
        );
        assert!(workspace.hub_problem_current(&selected, cx));
        let mut edited = selected.row.clone();
        edited.message.push_str(" changed");
        workspace.publish_build_problems(BuildProblems(vec![edited], None), cx);
        assert!(!workspace.hub_problem_current(&selected, cx));
        workspace.publish_build_problems(BuildProblems(Vec::new(), None), cx);
        assert!(!workspace.hub_problem_current(&selected, cx));
        cx.emit(HubComparison {
            checkout_current: std::sync::Arc::new(|| true),
            task: "3".into(),
            run: 1,
            root: path!("/copy").into(),
            problems: problems.clone().into(),
        })
    });
    panel.read_with(&cx, |panel, _| {
        let scope = panel.baselines.first().expect("baseline");
        let mut row = scope.rows.iter().next().expect("build problem").clone();
        row.message = "new warning".into();
        row.warning = true;
        assert!(scope.current(std::slice::from_ref(&row)).contains(&row));
        for mode in ["Test", "Coverage"] {
            row.build = Some(origin("first", mode));
            assert!(!scope.current(std::slice::from_ref(&row)).contains(&row));
        }
        row.build = Some(origin("first", "Build"));
        row.target = Some(((original, rel_path("main.rs")).into(), 0, 0));
        assert!(!scope.current(std::slice::from_ref(&row)).contains(&row));
    });
    let assert_waiting = |cx: &gpui::VisualTestContext, builds, servers| {
        panel.read_with(cx, |panel, _| {
            let scope = panel.baselines.first().expect("baseline");
            assert_eq!(
                (scope.pending_build.len(), scope.pending.len()),
                (builds, servers)
            );
        })
    };
    for (tree, module, mode, count) in [
        (original, "first", "Build", 2),
        (copy, "first", "Test", 2),
        (copy, "first", "Coverage", 2),
        (copy, "second", "Build", 1),
        (copy, "first", "Build", 0),
    ] {
        workspace.update(&mut cx, |_, cx| {
            cx.emit(BuildProblems(
                Vec::new(),
                Some((tree, origin(module, mode))),
            ))
        });
        assert_waiting(&cx, count, 1);
    }
    project.update(&mut cx, |_, cx| {
        cx.emit(project::Event::DiagnosticsUpdated {
            paths: vec![(copy, rel_path("main.rs")).into()],
            language_server_id: lsp::LanguageServerId(47),
        });
    });
    assert_waiting(&cx, 0, 1);
    let store = project.read_with(&cx, |project, _| project.lsp_store());
    for (root, server, count) in [
        (path!("/repo/main.rs"), 47, 1),
        (path!("/copy/main.rs"), 55, 1),
        (path!("/copy/main.rs"), 47, 0),
    ] {
        store.update(&mut cx, |store, cx| {
            store
                .update_diagnostics(
                    lsp::LanguageServerId(server),
                    lsp::PublishDiagnosticsParams {
                        uri: lsp::Uri::from_file_path(root).expect("test path"),
                        diagnostics: Vec::new(),
                        version: None,
                    },
                    None,
                    language::DiagnosticSourceKind::Pushed,
                    &[],
                    cx,
                )
                .expect("empty publication");
        });
        assert_waiting(&cx, 0, count);
    }
    project.update(&mut cx, |_, cx| {
        cx.emit(project::Event::LanguageServerRemoved(
            lsp::LanguageServerId(47),
        ))
    });
    assert_waiting(&cx, 0, 1);

    let inspection = HubProblem {
        server: Some(53),
        server_name: None,
        original_warning: None,
        merged_build: None,
        category: Some(("Rust".into(), "clippy".into(), "demo".into())),
        filter: "Inspect Code",
        warnings: true,
        group: None,
        previous: Default::default(),
        row: Problem {
            source: "LSP",
            build: None,
            warning: true,
            message: "only warning".into(),
            diagnostic: Some(workspace::ferron::ProblemDiagnostic {
                provider: "clippy".into(),
                code: Some("demo".into()),
                end: (0, 1),
            }),
            target: Some(((original, rel_path("main.rs")).into(), 0, 0)),
        },
    };
    workspace.update(&mut cx, |_, cx| {
        cx.emit(HubComparison {
            checkout_current: std::sync::Arc::new(|| true),
            task: "4".into(),
            run: 2,
            root: path!("/repo/.agent-hub-worktrees/3").into(),
            problems: vec![inspection],
        });
    });
    for mode in ["Build", "Test", "Coverage"] {
        for module in ["", "crates/app"] {
            let mut issue = problems.first().expect("test issue").clone();
            issue.server = None;
            issue.row.build = Some(origin(module, mode));
            issue.previous = std::sync::Arc::new(vec![issue.row.clone()]);
            workspace.update(&mut cx, |_, cx| {
                cx.emit(HubComparison {
                    checkout_current: std::sync::Arc::new(|| true),
                    task: "5".into(),
                    run: 1,
                    root: path!("/repo/.agent-hub-worktrees/3").into(),
                    problems: vec![issue],
                });
            });
            let expected = format!(".agent-hub-worktrees/3/{module}");
            let destination = origin(expected.trim_end_matches('/'), mode);
            for (event, waiting) in [(origin(module, mode), true), (destination.clone(), false)] {
                workspace.update(&mut cx, |workspace, cx| {
                    workspace.publish_build_problems(
                        BuildProblems(Vec::new(), Some((original, event))),
                        cx,
                    );
                });
                panel.read_with(&cx, |panel, _| {
                    let scope = panel.baselines.last().expect("mapped module");
                    assert_eq!(
                        scope
                            .pending_build
                            .contains(&(original, destination.clone())),
                        waiting
                    );
                    assert_eq!(scope.previous, scope.rows);
                    assert_eq!(
                        scope.current(&scope.rows.iter().cloned().collect::<Vec<_>>()),
                        scope.rows
                    );
                });
            }
        }
    }
    panel.update(&mut cx, |panel, _| {
        panel.baselines.retain(|saved| saved.task != "5")
    });
    let isolated = original;
    for (root, pending) in [
        (path!("/repo/main.rs"), true),
        (path!("/repo/.agent-hub-worktrees/3/main.rs"), false),
    ] {
        store.update(&mut cx, |store, cx| {
            store
                .update_diagnostics(
                    lsp::LanguageServerId(53),
                    lsp::PublishDiagnosticsParams {
                        uri: lsp::Uri::from_file_path(root).expect("path"),
                        diagnostics: Vec::new(),
                        version: None,
                    },
                    None,
                    language::DiagnosticSourceKind::Pushed,
                    &[],
                    cx,
                )
                .expect("empty Clippy publication");
        });
        panel.read_with(&cx, |panel, _| {
            assert!(panel.waiting.is_empty());
            let saved = panel.baselines.last().expect("inspection");
            assert_eq!(saved.task, "4");
            assert_eq!(saved.filter, "Inspect Code");
            assert_eq!(saved.rows.len(), 1);
            assert!(saved.files.iter().all(|path| path.worktree_id == isolated));
            assert_eq!(saved.pending.is_empty(), !pending);
            let diagnostic = saved.rows.iter().next().expect("selected LSP message");
            for mode in ["Build", "Test", "Coverage"] {
                for message in ["only warning", "unrelated warning"] {
                    let mut build = diagnostic.clone();
                    build.source = "Build";
                    build.diagnostic = None;
                    build.build = Some(origin("first", mode));
                    build.message = message.into();
                    let raw = [build, diagnostic.clone()];
                    assert_eq!(
                        combined_rows(&raw).len(),
                        if message == diagnostic.message { 1 } else { 2 }
                    );
                    assert_eq!(saved.current(&raw), saved.rows);
                }
            }
        });
    }
    panel.update(&mut cx, |panel, _| {
        let baseline = panel.baselines.last_mut().expect("inspection");
        baseline.filter = "All";
        baseline.category = None;
        let mut diagnostic = baseline.rows.iter().next().expect("diagnostic").clone();
        diagnostic.message = "missing `/opt/Team Green/private.h`".into();
        let mut other = diagnostic.clone();
        other.message = "missing `/opt/Team Green/other.h`".into();
        assert_eq!(
            workspace::ferron::clean_hub_message(&diagnostic.message),
            workspace::ferron::clean_hub_message(&other.message)
        );
        baseline.rows = [diagnostic.clone()].into();
        baseline.previous = baseline.rows.clone();
        assert_eq!(
            baseline.current(std::slice::from_ref(&diagnostic)),
            baseline.rows
        );
        assert_ne!(
            baseline.current(std::slice::from_ref(&other)),
            baseline.rows
        );
        let mut build = diagnostic.clone();
        build.source = "Build";
        build.diagnostic = None;
        build.build = Some(origin("first", "Test"));
        let both = [build.clone(), diagnostic.clone()];
        let mut neighbor = build.clone();
        neighbor.message = other.message.clone();
        let mut hidden = other.clone();
        hidden.warning = true;
        baseline
            .previous
            .extend([other.clone(), neighbor.clone(), hidden.clone()]);
        let mut raw = vec![neighbor.clone(), other.clone(), diagnostic.clone(), hidden];
        assert_eq!(baseline.current(&raw), baseline.rows);
        let mut added = diagnostic.clone();
        added.message = "new issue C".into();
        raw.push(added.clone());
        assert_eq!(baseline.current(&raw), [diagnostic.clone(), added].into());
        baseline.rows = combine_with_origins(&both, |merged, original| {
            baseline.pairs.insert(merged.clone(), original);
        })
        .into_iter()
        .collect();
        baseline.previous.extend(both.clone());
        assert_eq!(baseline.rows.len(), 1);
        for previous in [
            vec![neighbor.clone(), other.clone()],
            vec![neighbor.clone()],
            vec![other.clone()],
            Vec::new(),
        ] {
            let mut current = both.to_vec();
            current.extend(previous);
            assert_eq!(baseline.current(&current), baseline.rows);
        }

        // A newly reported component of B must not be hidden by its existing counterpart.
        baseline.previous.remove(&neighbor);
        let mut current = both.to_vec();
        current.extend([neighbor.clone(), other]);
        let mut expected = baseline.rows.clone();
        expected.insert(neighbor);
        assert_eq!(baseline.current(&current), expected);

        let mut strict_warning = diagnostic;
        strict_warning.warning = true;
        let mut prefixed = build;
        prefixed.warning = false;
        prefixed.message = format!("error: {}", strict_warning.message);
        let mut displayed_warning = strict_warning.clone();
        displayed_warning.warning = false;
        baseline.pairs.clear();
        let displayed = [prefixed.clone(), displayed_warning];
        baseline.rows = combine_with_origins(&displayed, |merged, original| {
            let mut selected = merged.clone();
            selected.warning = strict_warning.warning;
            baseline.pairs.insert(selected, original);
        })
        .into_iter()
        .map(|mut row| {
            row.warning = strict_warning.warning;
            row
        })
        .collect();
        let raw = [prefixed.clone(), strict_warning.clone()];
        baseline.previous = raw.iter().cloned().collect();
        assert_eq!(baseline.rows.len(), 1);
        assert_eq!(baseline.current(&raw), baseline.rows);
        let mut changed = raw.clone();
        changed[0].message.push_str(": changed");
        assert!(baseline.current(&changed).is_disjoint(&baseline.rows));
        assert_eq!(baseline.current(&changed).len(), 2);
        let mut changed = raw;
        changed[1].warning = false;
        assert!(baseline.current(&changed).is_disjoint(&baseline.rows));
        for remaining in [prefixed, strict_warning] {
            assert_eq!(
                baseline.current(std::slice::from_ref(&remaining)),
                [remaining].into()
            );
        }
        assert!(baseline.current(&[]).is_empty());
    });
}
