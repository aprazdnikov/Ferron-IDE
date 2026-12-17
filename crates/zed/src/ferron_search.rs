use command_palette::{CommandPaletteFilter, command_labels};
use editor::{Bias, Editor, SelectionEffects, scroll::Autoscroll};
use gpui::{Action, DismissEvent, FocusHandle, Task, WeakEntity};
use picker::{Picker, PickerDelegate, PreviewLayout, PreviewUpdate};
use project::{ProjectPath, Symbol, lsp_store::SymbolLocation};
use settings::UiLanguage;
use std::{cell::RefCell, rc::Rc};
use std::{sync::Arc, time::Duration};
use ui::{ListItem, prelude::*};
use util::ResultExt as _;
use workspace::{Workspace, notifications::NotifyTaskExt};

use workspace::ferron::SearchEverywhere;

enum Target {
    File(ProjectPath),
    Symbol(Box<Symbol>),
    Command(usize),
    Setting(usize),
    History,
}

const SCOPES: [(&str, &str); 7] = [
    ("", "All"),
    ("/", "Files"),
    ("@", "Classes"),
    ("#", "Symbols"),
    (">", "Actions"),
    (":", "Settings"),
    ("?", "History"),
];

fn split_query(query: &str) -> (&str, &str) {
    let query = query.trim();
    for (prefix, _) in SCOPES {
        if !prefix.is_empty()
            && let Some(rest) = query.strip_prefix(prefix)
        {
            return (prefix, rest.trim());
        }
    }
    ("", query)
}

fn class_kind(kind: language::SymbolKind) -> bool {
    use language::SymbolKind::*;
    matches!(kind, Class | Struct | Interface | Enum)
}

struct Setting {
    name: String,
    keywords: String,
    description: String,
    path: &'static str,
}

fn settings_index(cx: &App) -> Vec<Setting> {
    settings_ui::searchable_settings(cx)
        .into_iter()
        .map(|item| {
            let russian = UiLanguage::Russian;
            let keywords = format!(
                "{} {} {} {} {}",
                item.title,
                russian.translate(item.title),
                item.page,
                russian.translate(item.page),
                item.path
            )
            .to_lowercase();
            let name = format!(
                "{}  ·  {}",
                UiLanguage::label(cx, item.title),
                UiLanguage::label(cx, item.page)
            );
            Setting {
                name,
                keywords,
                description: UiLanguage::label(cx, item.description).to_string(),
                path: item.path,
            }
        })
        .collect()
}

struct Search {
    history: Rc<RefCell<Vec<String>>>,
    settings: Vec<Setting>,
    query: String,
    workspace: WeakEntity<Workspace>,
    project: gpui::Entity<project::Project>,
    focus: FocusHandle,
    commands: Vec<(String, String, Box<dyn Action>)>,
    results: Vec<(String, Target)>,
    selected: usize,
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _: &mut Context<Workspace>| {
        let history = Rc::new(RefCell::new(Vec::new()));
        workspace.register_action(move |workspace, _: &SearchEverywhere, window, cx| {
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
                history: history.clone(),
                settings: settings_index(cx),
                query: String::new(),
                workspace: cx.weak_entity(),
                project: workspace.project().clone(),
                focus,
                commands,
                results: Vec::new(),
                selected: 0,
            };
            workspace.toggle_modal(window, cx, move |window, cx| {
                let preview = picker_preview::editor_preview(search.project.clone(), window, cx);
                Picker::uniform_list_with_preview(search, preview, window, cx)
                    .initial_side_preview_height(rems_from_px(448_f32), window)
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
        settings::UiLanguage::label(cx, "Search by name or path…").into()
    }
    fn initial_preview_layout(&self, saved: Option<PreviewLayout>, _: &App) -> PreviewLayout {
        saved.unwrap_or(PreviewLayout::Right)
    }

    fn try_get_preview_data_for_match(&self, cx: &App) -> Option<PreviewUpdate> {
        let mut message = picker::HighlightedTextBuilder::default();
        if let Some((name, target)) = self.results.get(self.selected) {
            match target {
                Target::File(path) => {
                    return self
                        .project
                        .read(cx)
                        .absolute_path(path, cx)
                        .map(PreviewUpdate::from_path);
                }
                Target::Symbol(symbol) => return Some(PreviewUpdate::from_symbol(*symbol.clone())),
                Target::Setting(index) => {
                    let setting = self.settings.get(*index)?;
                    message.push_plain(format!(
                        "{name}\n\n{}\n\n{}",
                        setting.description, setting.path
                    ));
                }
                Target::Command(index) => {
                    let (_, _, action) = self.commands.get(*index)?;
                    message.push_plain(format!("{name}\n\n{}", action.name()));
                }
                Target::History => message.push_plain(format!(
                    "{}\n\n{name}",
                    UiLanguage::label(cx, "Repeat search")
                )),
            }
        }
        Some(PreviewUpdate::message(message.build()))
    }

    fn render_header(
        &self,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<gpui::AnyElement> {
        let current = split_query(&self.query).0;
        let mut row = h_flex()
            .flex_wrap()
            .gap_0p5()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant);
        for (prefix, title) in SCOPES {
            let text = UiLanguage::label(cx, title);
            let name = if prefix.is_empty() {
                text.to_string()
            } else {
                format!("{text}  {prefix}")
            };
            let select = cx.listener(move |picker, _: &gpui::ClickEvent, window, cx| {
                let query = picker.query(cx);
                let (old, text) = split_query(&query);
                let text = if prefix == "?" || old == "?" {
                    ""
                } else {
                    text
                };
                picker.set_query(&format!("{prefix}{text}"), window, cx);
            });
            row = if prefix == "?" {
                row.child(
                    IconButton::new(title, IconName::Clock)
                        .tooltip(ui::Tooltip::text(name))
                        .toggle_state(prefix == current)
                        .on_click(select),
                )
            } else {
                row.child(
                    Button::new(title, text)
                        .size(ButtonSize::Compact)
                        .tooltip(ui::Tooltip::text(name))
                        .toggle_state(prefix == current)
                        .on_click(select),
                )
            };
        }
        if current == "?" {
            row = row.child(
                IconButton::new("clear", IconName::Trash)
                    .tooltip(ui::Tooltip::text(UiLanguage::label(
                        cx,
                        "Clear search history",
                    )))
                    .on_click(cx.listener(|picker, _, window, cx| {
                        picker.delegate.history.borrow_mut().clear();
                        picker.update_matches(picker.query(cx), window, cx);
                    })),
            );
        }
        Some(row.into_any_element())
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
        self.query = query.trim().to_owned();
        let (prefix, text) = split_query(&self.query);
        let scope = prefix.chars().next();
        let query = text.to_owned();
        let needle = query.to_lowercase();
        let limit = if scope.is_some() { 100 } else { 10 };
        if scope == Some('?') {
            self.results = self
                .history
                .borrow()
                .iter()
                .filter(|query| query.to_lowercase().contains(&needle))
                .map(|query| (query.clone(), Target::History))
                .collect();
            return Task::ready(());
        }
        let mut settings = Vec::new();
        if scope.is_none() || scope == Some(':') {
            let mut hits = self
                .settings
                .iter()
                .enumerate()
                .filter(|(_, setting)| {
                    needle
                        .split_whitespace()
                        .all(|word| setting.keywords.contains(word))
                })
                .collect::<Vec<_>>();
            hits.sort_by_key(|(_, setting)| {
                (
                    setting.path != needle,
                    !setting.name.to_lowercase().starts_with(&needle),
                )
            });
            settings.extend(
                hits.into_iter()
                    .take(limit)
                    .map(|(index, setting)| (setting.name.clone(), Target::Setting(index))),
            );
        }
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
                        .chain(settings)
                        .collect();
                    cx.notify();
                })
                .log_err();
            if query.is_empty() || !matches!(scope, None | Some('#' | '@')) {
                return;
            }
            timer.await;
            let symbols = project.update(cx, |project, cx| project.symbols(&query, cx));
            let Some(symbols) = symbols.await.log_err() else {
                return;
            };
            picker
                .update(cx, |picker, cx| {
                    let hits = symbols
                        .into_iter()
                        .filter(|symbol| scope != Some('@') || class_kind(symbol.kind))
                        .take(limit)
                        .map(|symbol| {
                            let path = match &symbol.path {
                                SymbolLocation::InProject(path) => {
                                    path.path.as_unix_str().to_string()
                                }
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
        let (kind, icon) = match target {
            Target::File(_) => ("File", IconName::File),
            Target::Symbol(symbol) if class_kind(symbol.kind) => ("Class", IconName::Code),
            Target::Symbol(_) => ("Symbol", IconName::Code),
            Target::History => ("History", IconName::Clock),
            Target::Setting(_) => ("Setting", IconName::Settings),
            Target::Command(_) => ("Action", IconName::BoltOutlined),
        };
        Some(
            ListItem::new(index)
                .inset(true)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .gap_2()
                        .child(Icon::new(icon).size(IconSize::Small).color(if selected {
                            Color::Accent
                        } else {
                            Color::Muted
                        }))
                        .child(div().w_20().child(
                            Label::new(settings::UiLanguage::label(cx, kind)).color(Color::Muted),
                        ))
                        .child(Label::new(name.clone()).truncate()),
                ),
        )
    }

    fn confirm_update_query(
        &mut self,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<String> {
        let (query, target) = self.results.get(self.selected)?;
        matches!(target, Target::History).then(|| query.clone())
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some((_, target)) = self.results.get(self.selected) else {
            return;
        };
        if !split_query(&self.query).1.is_empty() {
            let mut history = self.history.borrow_mut();
            history.retain(|entry| entry != &self.query);
            history.insert(0, self.query.clone());
            history.truncate(20);
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        window.focus(&self.focus, cx);
        cx.emit(DismissEvent);
        match target {
            Target::History => return,
            Target::Setting(index) => {
                if let Some(setting) = self.settings.get(*index) {
                    window.dispatch_action(
                        Box::new(zed_actions::OpenSettingsAt {
                            path: setting.path.to_string(),
                            target: Some(zed_actions::OpenSettingsAtTarget::User),
                        }),
                        cx,
                    );
                }
            }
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
