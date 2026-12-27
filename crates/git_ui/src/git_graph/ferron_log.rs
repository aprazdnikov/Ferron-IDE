use super::*;
use settings::UiLanguage;
use workspace::dock::{DockPosition, Panel, PanelEvent};

actions!(ferron, [ToggleGitLog]);

struct GitLog {
    owner: WeakEntity<Workspace>,
    store: Entity<GitStore>,
    focus: FocusHandle,
    filter: Entity<Editor>,
    graph: Option<Entity<GitGraph>>,
    collapsed: collections::HashSet<String>,
    rows: Vec<BranchRow>,
    displayed_branches: Option<(Arc<[git::repository::Branch]>, UiLanguage)>,
    show_tree: bool,
}

#[derive(Clone)]
struct BranchRow {
    title: String,
    depth: usize,
    kind: RowKind,
}

#[derive(Clone)]
enum RowKind {
    Group(String),
    Branch(SharedString, bool),
}

pub(super) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        let owner = cx.weak_entity();
        let store = workspace.project().read(cx).git_store().clone();
        let panel = cx.new(|cx| {
            let filter = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text(UiLanguage::label(cx, "Find branch"), window, cx);
                editor
            });
            cx.subscribe(&filter, |this: &mut GitLog, _, event, cx| {
                if matches!(event, editor::EditorEvent::Edited { .. }) {
                    this.displayed_branches = None;
                    cx.notify();
                }
            })
            .detach();
            cx.subscribe(&store, |_: &mut GitLog, _, event, cx| match event {
                GitStoreEvent::ActiveRepositoryChanged(_)
                | GitStoreEvent::RepositoryRemoved(_)
                | GitStoreEvent::RepositoryAdded => cx.notify(),
                GitStoreEvent::RepositoryUpdated(
                    _,
                    RepositoryEvent::BranchListChanged | RepositoryEvent::HeadChanged,
                    true,
                ) => cx.notify(),
                _ => {}
            })
            .detach();
            GitLog {
                owner,
                store,
                focus: cx.focus_handle(),
                filter,
                graph: None,
                collapsed: Default::default(),
                rows: vec![],
                displayed_branches: None,
                show_tree: true,
            }
        });
        workspace.add_panel(panel, window, cx);
        workspace.register_action(|workspace, _: &ToggleGitLog, window, cx| {
            workspace.toggle_panel_focus::<GitLog>(window, cx);
        });
    })
    .detach();
}

impl EventEmitter<PanelEvent> for GitLog {}
impl Focusable for GitLog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Panel for GitLog {
    fn persistent_name() -> &'static str {
        "Git Log"
    }
    fn panel_key() -> &'static str {
        "FerronGitLog"
    }
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }
    fn position_is_valid(&self, p: DockPosition) -> bool {
        p == DockPosition::Bottom
    }
    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}
    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(410.)
    }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::GitGraph)
    }
    fn icon_tooltip(&self, _: &Window, cx: &App) -> Option<&'static str> {
        Some(UiLanguage::label(cx, "Git Log"))
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleGitLog)
    }
    fn activation_priority(&self) -> u32 {
        11
    }
}

fn branch_rows(
    branches: &[git::repository::Branch],
    query: &str,
    collapsed: &collections::HashSet<String>,
    language: UiLanguage,
) -> Vec<BranchRow> {
    let query = query.trim().to_lowercase();
    let mut rows = Vec::new();
    for remote in [false, true] {
        let root = if remote {
            "Remote branches"
        } else {
            "Local branches"
        };
        let mut entries: Vec<_> = branches
            .iter()
            .filter(|b| {
                b.is_remote() == remote
                    && (query.is_empty() || b.name().to_lowercase().contains(&query))
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        entries.sort_by(|left, right| left.name().split('/').cmp(right.name().split('/')));
        rows.push(BranchRow {
            title: language.translate(root).to_owned(),
            depth: 0,
            kind: RowKind::Group(root.into()),
        });
        if query.is_empty() && collapsed.contains(root) {
            continue;
        }
        let mut groups = collections::HashSet::default();
        for branch in entries {
            let mut prefix = root.to_owned();
            for (depth, part) in branch.name().split('/').enumerate() {
                prefix.push('/');
                prefix.push_str(part);
                if prefix.len() == root.len() + 1 + branch.name().len() {
                    rows.push(BranchRow {
                        title: part.to_owned(),
                        depth: depth + 1,
                        kind: RowKind::Branch(branch.ref_name.clone(), branch.is_head),
                    });
                } else {
                    if groups.insert(prefix.clone()) {
                        rows.push(BranchRow {
                            title: part.to_owned(),
                            depth: depth + 1,
                            kind: RowKind::Group(prefix.clone()),
                        });
                    }
                    if query.is_empty() && collapsed.contains(&prefix) {
                        break;
                    }
                }
            }
        }
    }
    rows
}

impl GitLog {
    fn select(&mut self, source: LogSource, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(graph) = &self.graph {
            graph.update(cx, |graph, cx| {
                if graph.log_source != source {
                    graph.clear_selection();
                    graph.log_source = source;
                    graph.invalidate_state(cx);
                    graph.table_interaction_state.update(cx, |state, cx| {
                        state.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    });
                    graph.fetch_initial_graph_data(cx);
                }
                window.focus(&graph.focus_handle, cx);
            });
            cx.notify();
        }
    }

    fn branch_row(&self, index: usize, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let row = self.rows.get(index)?.clone();
        let colors = cx.theme().colors();
        let (icon, selected, head) = match &row.kind {
            RowKind::Group(key) => {
                let closed =
                    self.collapsed.contains(key) && self.filter.read(cx).text(cx).trim().is_empty();
                (
                    if closed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    },
                    false,
                    false,
                )
            }
            RowKind::Branch(name, head) => {
                let selected = self.graph.as_ref().is_some_and(|graph| {
                    matches!(&graph.read(cx).log_source, LogSource::Branch(branch) if branch == name)
                });
                (IconName::GitBranch, selected, *head)
            }
        };
        let item = h_flex()
            .id(("log-ref", index))
            .h(px(25.))
            .w_full()
            .pl(px(6. + row.depth.min(7) as f32 * 12.))
            .pr_1()
            .gap_1()
            .cursor_pointer()
            .when(selected, |el| el.bg(colors.element_selected))
            .hover(|el| el.bg(colors.element_hover))
            .child(Icon::new(icon).size(IconSize::Small).color(if head {
                Color::Warning
            } else {
                Color::Muted
            }))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(Label::new(row.title).size(LabelSize::Small).truncate()),
            )
            .when(head, |el| {
                el.child(
                    Label::new("HEAD")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            });
        let item = match row.kind {
            RowKind::Group(key) => item.on_click(cx.listener(move |this, _, _, cx| {
                if !this.filter.read(cx).text(cx).trim().is_empty() {
                    return;
                }
                this.displayed_branches = None;
                if !this.collapsed.remove(&key) {
                    this.collapsed.insert(key.clone());
                }
                cx.notify();
            })),
            RowKind::Branch(name, _) => {
                item.tooltip(Tooltip::text(name.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(LogSource::Branch(name.clone()), window, cx)
                    }))
            }
        };
        Some(item)
    }

    fn tree(&self, source: &LogSource, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let filter = h_flex()
            .m_1()
            .px_2()
            .gap_1()
            .h_8()
            .rounded_md()
            .border_1()
            .border_color(colors.border)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(div().min_w_0().flex_1().child(self.filter.clone()));
        let all = Button::new("log-all", UiLanguage::label(cx, "All branches"))
            .toggle_state(*source == LogSource::All)
            .on_click(cx.listener(|this, _, window, cx| this.select(LogSource::All, window, cx)));
        let rows = uniform_list(
            "log-branches",
            self.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| this.branch_row(index, cx))
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0();
        v_flex()
            .w(px(215.))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(colors.border_variant)
            .child(filter)
            .child(all)
            .when(
                self.rows.is_empty() && !self.filter.read(cx).text(cx).trim().is_empty(),
                |el| {
                    el.child(
                        Label::new(UiLanguage::label(cx, "No branches found"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                },
            )
            .child(rows)
    }
}

impl Render for GitLog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .track_focus(&self.focus)
            .bg(cx.theme().colors().editor_background);
        let Some(repo) = self.store.read(cx).active_repository() else {
            self.graph = None;
            self.displayed_branches = None;
            self.rows.clear();
            return root
                .p_3()
                .child(Label::new(UiLanguage::label(cx, "No Git repository")).color(Color::Muted));
        };
        let id = repo.read(cx).id;
        if self
            .graph
            .as_ref()
            .is_none_or(|graph| graph.read(cx).repo_id != id)
        {
            self.graph = Some(cx.new(|cx| {
                GitGraph::new(
                    id,
                    self.store.clone(),
                    self.owner.clone(),
                    Some(LogSource::All),
                    window,
                    cx,
                )
            }));
            self.collapsed.clear();
            self.displayed_branches = None;
        }
        let Some(graph) = self.graph.clone() else {
            return root;
        };
        if self.focus.is_focused(window) {
            window.focus(&graph.focus_handle(cx), cx);
        }
        let source = graph.read(cx).log_source.clone();
        let repo = repo.read(cx);
        let language = UiLanguage::current(cx);
        if self.show_tree
            && self
                .displayed_branches
                .as_ref()
                .is_none_or(|(branches, lang)| {
                    !Arc::ptr_eq(branches, &repo.branch_list) || *lang != language
                })
        {
            self.displayed_branches = Some((repo.branch_list.clone(), language));
            self.rows = branch_rows(
                &repo.branch_list,
                &self.filter.read(cx).text(cx),
                &self.collapsed,
                UiLanguage::current(cx),
            );
        }
        let label = match &source {
            LogSource::Branch(name) => name
                .as_str()
                .strip_prefix("refs/heads/")
                .or_else(|| name.as_str().strip_prefix("refs/remotes/"))
                .unwrap_or(name.as_str())
                .to_string(),
            _ => UiLanguage::label(cx, "All branches").to_owned(),
        };
        root.child(
            h_flex()
                .h(px(32.))
                .px_2()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(UiLanguage::label(cx, "Git Log")))
                .when(crate::hub_git_enabled(cx), |row| {
                    let root = repo.work_directory_abs_path.to_path_buf();
                    row.child(
                        Button::new("hub-explain", UiLanguage::label(cx, "Hub: Explain commit"))
                            .tab_index(0isize)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(commit) = this
                                    .graph
                                    .as_ref()
                                    .and_then(|graph| graph.read(cx).selected_commit_sha)
                                {
                                    window.dispatch_action(
                                        Box::new(workspace::ferron::HubSources::Git {
                                            root: root.clone(),
                                            request: workspace::ferron::GitRequest::Explain(
                                                commit.to_string(),
                                            ),
                                        }),
                                        cx,
                                    );
                                }
                            })),
                    )
                })
                .child(
                    Button::new("branches", UiLanguage::label(cx, "Branches"))
                        .toggle_state(self.show_tree)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_tree = !this.show_tree;
                            cx.notify();
                        })),
                )
                .child(
                    Label::new(label)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                )
                .when_some(repo.branch_list_error.clone(), |el, error| {
                    el.child(Label::new(error).color(Color::Error).truncate())
                }),
        )
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .when(self.show_tree, |el| el.child(self.tree(&source, cx)))
                .child(div().flex_1().min_w_0().h_full().child(graph)),
        )
    }
}

#[test]
fn filters_nested_names_and_preserves_remote_identity() {
    let branches = [
        "refs/heads/feature/team/b",
        "refs/heads/feature-tools",
        "refs/heads/feature/team/a",
        "refs/remotes/origin/feature/team/a",
    ]
    .map(|name| git::repository::Branch {
        ref_name: name.into(),
        is_head: name.ends_with("/b"),
        upstream: None,
        most_recent_commit: None,
    });
    let mut collapsed = collections::HashSet::default();
    let titles = |rows: Vec<BranchRow>| rows.into_iter().map(|row| row.title).collect::<Vec<_>>();
    let rows = branch_rows(&branches, "", &collapsed, UiLanguage::English);
    assert_eq!(
        titles(rows),
        [
            "Local branches",
            "feature",
            "team",
            "a",
            "b",
            "feature-tools",
            "Remote branches",
            "origin",
            "feature",
            "team",
            "a"
        ]
    );
    collapsed.insert("Local branches/feature".to_owned());
    let rows = branch_rows(&branches, "", &collapsed, UiLanguage::English);
    assert!(!rows.iter().any(|row| row.title == "b"));
    let rows = branch_rows(&branches, "TEAM/A", &collapsed, UiLanguage::English);
    let refs = rows
        .iter()
        .filter_map(|row| match &row.kind {
            RowKind::Branch(name, _) => Some(name.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        refs,
        [
            "refs/heads/feature/team/a",
            "refs/remotes/origin/feature/team/a"
        ]
    );
}
