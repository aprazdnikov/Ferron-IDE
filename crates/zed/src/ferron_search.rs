use command_palette::{CommandPaletteFilter, command_labels};
use editor::{Bias, Editor, SelectionEffects, scroll::Autoscroll};
use gpui::{Action, DismissEvent, FocusHandle, Task, WeakEntity};
use picker::{Picker, PickerDelegate};
use project::{ProjectPath, Symbol, lsp_store::SymbolLocation};
use std::{sync::Arc, time::Duration};
use ui::{ListItem, prelude::*};
use util::ResultExt as _;
use workspace::{Workspace, notifications::NotifyTaskExt};

gpui::actions!(ferron, [SearchEverywhere]);

enum Target {
    File(ProjectPath),
    Symbol(Box<Symbol>),
    Command(usize),
}

struct Search {
    workspace: WeakEntity<Workspace>,
    project: gpui::Entity<project::Project>,
    focus: FocusHandle,
    commands: Vec<(String, String, Box<dyn Action>)>,
    results: Vec<(String, Target)>,
    selected: usize,
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _: &mut Context<Workspace>| {
        workspace.register_action(|workspace, _: &SearchEverywhere, window, cx| {
            let Some(focus) = window.focused(cx) else {
                return;
            };
            let filter = CommandPaletteFilter::try_global(cx);
            let labels = command_labels(cx);
            let mut commands = window
                .available_actions(cx)
                .into_iter()
                .filter(|action| !filter.is_some_and(|filter| filter.is_hidden(action.as_ref())))
                .map(|action| {
                    let (display, keywords) = labels(action.as_ref());
                    (display, keywords, action)
                })
                .collect::<Vec<_>>();
            commands.sort_by(|left, right| left.0.cmp(&right.0));
            let search = Search {
                workspace: cx.weak_entity(),
                project: workspace.project().clone(),
                focus,
                commands,
                results: Vec::new(),
                selected: 0,
            };
            workspace.toggle_modal(window, cx, move |window, cx| {
                Picker::uniform_list(search, window, cx)
            });
        });
    })
    .detach();
}

impl PickerDelegate for Search {
    type ListItem = ListItem;
    fn name() -> &'static str {
        "Search Everywhere"
    }
    fn placeholder_text(&self, _: &mut Window, cx: &mut App) -> Arc<str> {
        settings::UiLanguage::label(cx, "Search Everywhere   / Files    # Symbols    > Actions")
            .into()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected = index;
    }
    fn match_count(&self) -> usize {
        self.results.len()
    }
    fn dismissed(&mut self, _: &mut Window, _: &mut Context<Picker<Self>>) {}

    fn update_matches(
        &mut self,
        query: String,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.results.clear();
        self.selected = 0;
        let project = self.project.clone();
        let query = query.trim();
        let scope = query
            .chars()
            .next()
            .filter(|c| matches!(c, '/' | '#' | '>'));
        let query = scope
            .and_then(|prefix| query.strip_prefix(prefix))
            .unwrap_or(query)
            .trim()
            .to_owned();
        let needle = query.to_lowercase();
        let limit = if scope.is_some() { 100 } else { 10 };
        let commands = if scope.is_none() || scope == Some('>') {
            self.commands
                .iter()
                .enumerate()
                .filter(|(_, (_, name, _))| {
                    needle.split_whitespace().all(|word| name.contains(word))
                })
                .take(limit)
                .map(|(index, (name, _, _))| (name.clone(), Target::Command(index)))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let trees = project
            .read(cx)
            .visible_worktrees(cx)
            .filter(|_| scope.is_none() || scope == Some('/'))
            .map(|tree| tree.read(cx).snapshot())
            .collect::<Vec<_>>();
        let debounce = cx.background_executor().timer(Duration::from_millis(45));
        let files = cx.background_spawn(async move {
            if !needle.is_empty() && !trees.is_empty() {
                debounce.await;
            }
            let mut files = Vec::new();
            for tree in trees {
                for entry in tree.files(false, 0) {
                    let path = entry.path.as_unix_str();
                    if path.to_lowercase().contains(&needle) {
                        files.push((
                            format!("{}/{path}", tree.root_name().as_unix_str()),
                            ProjectPath {
                                worktree_id: tree.id(),
                                path: entry.path.clone(),
                            },
                        ));
                        if files.len() == limit {
                            return files;
                        }
                    }
                }
            }
            files
        });
        let timer = cx.background_executor().timer(Duration::from_millis(120));
        cx.spawn(async move |picker, cx| {
            let files = files.await;
            picker
                .update(cx, |picker, cx| {
                    picker.delegate.results = files
                        .into_iter()
                        .map(|(name, path)| (name, Target::File(path)))
                        .chain(commands)
                        .collect();
                    cx.notify();
                })
                .log_err();
            if query.is_empty() || !matches!(scope, None | Some('#')) {
                return;
            }
            timer.await;
            let symbols = project.update(cx, |project, cx| project.symbols(&query, cx));
            let Some(symbols) = symbols.await.log_err() else {
                return;
            };
            picker
                .update(cx, |picker, cx| {
                    let hits = symbols.into_iter().take(limit).map(|symbol| {
                        let path = match &symbol.path {
                            SymbolLocation::InProject(path) => path.path.as_unix_str().to_string(),
                            SymbolLocation::OutsideProject { abs_path, .. } => {
                                abs_path.to_string_lossy().into_owned()
                            }
                        };
                        (
                            format!(
                                "{}   {}:{}",
                                symbol.name,
                                path,
                                symbol.range.start.0.row + 1
                            ),
                            Target::Symbol(Box::new(symbol)),
                        )
                    });
                    picker.delegate.results.extend(hits);
                    cx.notify();
                })
                .log_err();
        })
    }

    fn finalize_update_matches(
        &mut self,
        _: String,
        _: Duration,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> bool {
        // A slow language server must not delay opening an already selected file or command.
        !self.results.is_empty()
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<ListItem> {
        let (name, target) = self.results.get(index)?;
        let kind = match target {
            Target::File(_) => "File",
            Target::Symbol(_) => "Symbol",
            Target::Command(_) => "Action",
        };
        Some(
            ListItem::new(index)
                .inset(true)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().w_20().child(
                            Label::new(settings::UiLanguage::label(cx, kind)).color(Color::Muted),
                        ))
                        .child(Label::new(name.clone()).truncate()),
                ),
        )
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some((_, target)) = self.results.get(self.selected) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        window.focus(&self.focus, cx);
        cx.emit(DismissEvent);
        match target {
            Target::Command(index) => {
                if let Some((_, _, action)) = self.commands.get(*index) {
                    window.dispatch_action(action.boxed_clone(), cx)
                }
            }
            Target::File(path) => workspace
                .update(cx, |workspace, cx| {
                    workspace.open_path(path.clone(), None, true, window, cx)
                })
                .detach_and_notify_err(self.workspace.clone(), window, cx),
            Target::Symbol(symbol) => {
                let project = self.project.clone();
                let buffer =
                    project.update(cx, |project, cx| project.open_buffer_for_symbol(symbol, cx));
                let start = symbol.range.start;
                cx.spawn_in(window, async move |_, cx| {
                    let buffer = buffer.await?;
                    workspace.update_in(cx, |workspace, window, cx| {
                        let point = buffer.read(cx).clip_point_utf16(start, Bias::Left);
                        let editor = workspace.open_project_item::<Editor>(
                            None, buffer, true, true, true, true, window, cx,
                        );
                        editor.update(cx, |editor, cx| {
                            editor.change_selections(
                                SelectionEffects::scroll(Autoscroll::center()).unfold(),
                                window,
                                cx,
                                |selections| selections.select_ranges([point..point]),
                            );
                        });
                    })?;
                    anyhow::Ok(())
                })
                .detach_and_notify_err(self.workspace.clone(), window, cx);
            }
        }
    }
}
