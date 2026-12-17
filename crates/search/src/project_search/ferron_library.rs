use super::*;
use db::kvp::KeyValueStore;
use settings::UiLanguage;
use std::collections::BTreeMap;
use workspace::notifications::NotifyTaskExt;

const KEY: &str = "ferron.structural.templates.v1";
const PAGE: usize = 4;
type Entry = (String, String, Option<String>, u8);
type Saved = BTreeMap<String, Entry>;

#[derive(Default)]
struct Library {
    saved: Saved,
    history: Vec<Entry>,
    writing: bool,
    loaded: bool,
}
impl Global for Library {}

impl Library {
    fn remember(&mut self, entry: Entry) {
        self.history.retain(|previous| previous != &entry);
        self.history.insert(0, entry);
        self.history.truncate(20);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TabKind {
    Examples,
    Saved,
    History,
}

pub(super) struct Panel {
    name: Entity<Editor>,
    _name_subscription: Subscription,
    tab: TabKind,
    page: usize,
    error: Option<String>,
}

fn examples() -> Vec<(String, Entry)> {
    [
        ("Rust", "Some", "Some($x:identifier$)", "Some($x$.clone())"),
        ("Python", "print", "print($x$)", "logger.info($x$)"),
        (
            "Java",
            "System.out.println",
            "System.out.println($x$)",
            "logger.info($x$)",
        ),
        (
            "Kotlin",
            "println",
            "println($x:string$)",
            "logger.info($x$)",
        ),
        ("Go", "fmt.Println", "fmt.Println($x$)", "log.Println($x$)"),
        (
            "JS / TS",
            "console.log",
            "console.log($x:call$)",
            "console.debug($x$)",
        ),
        ("Python", "range", "range($n:number$)", "range(0, $n$)"),
        ("Rust", "Err", "Err($x:call$)", "Err($x$.into())"),
    ]
    .into_iter()
    .map(|(name, seed, pattern, replacement)| {
        (
            name.into(),
            (
                seed.into(),
                pattern.into(),
                Some(replacement.into()),
                SearchOptions::CASE_SENSITIVE.bits(),
            ),
        )
    })
    .collect()
}

fn flags() -> SearchOptions {
    SearchOptions::REGEX | SearchOptions::CASE_SENSITIVE | SearchOptions::WHOLE_WORD
}

impl ProjectSearchView {
    fn current_entry(&self, cx: &App) -> Option<Entry> {
        let pattern = self.template(cx)?;
        let replacement = self.replace_enabled.then(|| self.replacement(cx));
        let query = self.search_query_text(cx);
        if query.trim().is_empty() || !Editor::valid_code_template(&pattern, replacement.as_deref())
        {
            return None;
        }
        Some((
            query,
            pattern,
            replacement,
            (self.search_options & flags()).bits(),
        ))
    }

    pub(super) fn remember_template(&self, cx: &mut App) {
        if let Some(entry) = self.current_entry(cx) {
            cx.default_global::<Library>().remember(entry);
        }
    }

    fn load_template(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.template_editor.clone() else {
            return;
        };
        let (query, pattern, replacement, options) = entry;
        self.pending_replace_all = false;
        self.pending_replace_next = false;
        self.set_search_editor(SearchInputKind::Query, query, window, cx);
        self.search_options.remove(flags());
        self.search_options
            .insert(SearchOptions::from_bits_truncate(*options) & flags());
        self.adjust_query_regex_language(cx);
        self.replace_enabled = replacement.is_some();
        self.replacement_editor.update(cx, |editor, cx| {
            editor.set_text(replacement.clone().unwrap_or_default(), window, cx)
        });
        editor.update(cx, |editor, cx| {
            editor.set_text(pattern.clone(), window, cx)
        });
        self.library = None;
        editor.focus_handle(cx).focus(window, cx);
        if !self.is_dirty(cx) {
            self.search(SearchMode::Manual, cx);
        }
        cx.notify();
    }
}

impl ProjectSearchBar {
    pub(super) fn library_button(
        &self,
        search: &ProjectSearchView,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        Button::new("templates", UiLanguage::label(cx, "Template library"))
            .toggle_state(search.library.is_some())
            .on_click(cx.listener(|this, _, window, cx| {
                let Some(view) = &this.active_project_search else {
                    return;
                };
                view.update(cx, |view, cx| {
                    if view.library.take().is_none() {
                        let mut error = None;
                        if !cx.default_global::<Library>().loaded {
                            match KeyValueStore::global(cx).read_kvp(KEY).and_then(|json| {
                                Ok(serde_json::from_str::<Saved>(
                                    json.as_deref().unwrap_or("{}"),
                                )?)
                            }) {
                                Ok(saved) => {
                                    let library = cx.default_global::<Library>();
                                    library.saved = saved;
                                    library.loaded = true;
                                }
                                Err(err) => error = Some(err.to_string()),
                            }
                        }
                        let name = cx.new(|cx| {
                            let mut editor = Editor::single_line(window, cx);
                            editor.set_placeholder_text(
                                UiLanguage::label(cx, "Template name"),
                                window,
                                cx,
                            );
                            editor
                        });
                        let subscription = cx.observe(&name, |_, _, cx| cx.notify());
                        view.library = Some(Panel {
                            _name_subscription: subscription,
                            name,
                            tab: TabKind::Examples,
                            page: 0,
                            error,
                        });
                    }
                    cx.notify();
                });
            }))
    }

    fn change_panel(&self, cx: &mut App, change: impl FnOnce(&mut Panel)) {
        if let Some(view) = &self.active_project_search {
            view.update(cx, |view, cx| {
                if let Some(panel) = view.library.as_mut() {
                    change(panel);
                    cx.notify();
                }
            });
        }
    }

    fn persist(&self, delete: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.active_project_search else {
            return;
        };
        let search = view.read(cx);
        let Some(panel) = &search.library else { return };
        let Some(library) = cx.try_global::<Library>() else {
            return;
        };
        if library.writing || !library.loaded {
            return;
        }
        let mut saved = library.saved.clone();
        if let Some(name) = delete {
            saved.remove(&name);
        } else {
            let name = panel.name.read(cx).text(cx).trim().to_owned();
            let Some(entry) = search.current_entry(cx).filter(|_| !name.is_empty()) else {
                let error = UiLanguage::label(cx, "Enter a name, search query and valid template");
                self.change_panel(cx, |panel| panel.error = Some(error.into()));
                return;
            };
            saved.insert(name, entry);
        }
        let workspace = search.workspace.clone();
        let db = KeyValueStore::global(cx);
        self.change_panel(cx, |panel| {
            panel.error = None;
            panel.tab = TabKind::Saved;
            panel.page = 0;
        });
        cx.default_global::<Library>().writing = true;
        cx.spawn(async move |_, cx| {
            let result = async {
                db.write_kvp(KEY.into(), serde_json::to_string(&saved)?)
                    .await
            }
            .await;
            cx.update(|cx| {
                let library = cx.default_global::<Library>();
                library.writing = false;
                if result.is_ok() {
                    library.saved = saved;
                }
                cx.refresh_windows();
            });
            result
        })
        .detach_and_notify_err(workspace, window, cx);
    }

    pub(super) fn render_library(&self, panel: &Panel, cx: &Context<Self>) -> impl IntoElement {
        let label = |text| UiLanguage::label(cx, text);
        let library = cx.global::<Library>();
        let entries = match panel.tab {
            TabKind::Examples => examples(),
            TabKind::Saved => library
                .saved
                .iter()
                .map(|(name, entry)| (name.clone(), entry.clone()))
                .collect(),
            TabKind::History => library
                .history
                .iter()
                .map(|entry| (entry.0.clone(), entry.clone()))
                .collect(),
        };
        let pages = entries.len().div_ceil(PAGE).max(1);
        let page = panel.page.min(pages - 1);
        let mut tabs = h_flex().flex_wrap().gap_1();
        for (tab, title) in [
            (TabKind::Examples, "Examples"),
            (TabKind::Saved, "Saved templates"),
            (TabKind::History, "History"),
        ] {
            tabs = tabs.child(
                Button::new(title, label(title))
                    .toggle_state(panel.tab == tab)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change_panel(cx, |panel| {
                            panel.tab = tab;
                            panel.page = 0;
                        });
                    })),
            );
        }
        tabs = tabs
            .child(div().flex_1())
            .child(
                input_base_styles(cx.theme().colors().border, |row| row.w_48()).child(
                    div()
                        .flex_1()
                        .child(render_text_input(&panel.name, None, cx)),
                ),
            )
            .child(
                Button::new(
                    "save-template",
                    label(
                        if library
                            .saved
                            .contains_key(panel.name.read(cx).text(cx).trim())
                        {
                            "Update template"
                        } else {
                            "Save"
                        },
                    ),
                )
                .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                .disabled(library.writing || !library.loaded)
                .on_click(cx.listener(|this, _, window, cx| this.persist(None, window, cx))),
            );
        let mut list = v_flex()
            .ml_6()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(cx.theme().colors().element_background)
            .child(tabs);
        if let Some(error) = &panel.error {
            list = list.child(Label::new(error.clone()).color(Color::Error));
        }
        if entries.is_empty() {
            list = list.child(Label::new(label("No templates yet")).color(Color::Muted));
        }
        for (index, (name, entry)) in entries.into_iter().enumerate().skip(page * PAGE).take(PAGE) {
            let title = entry.2.as_ref().map_or_else(
                || entry.1.clone(),
                |replacement| format!("{}  →  {}", entry.1, replacement),
            );
            let saved = panel.tab == TabKind::Saved;
            let load_name = name.clone();
            list = list.child(
                h_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .id(("load-template", index))
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|row| row.bg(cx.theme().colors().element_hover))
                            .child(
                                div()
                                    .w_32()
                                    .overflow_hidden()
                                    .child(Label::new(load_name).color(Color::Accent).truncate()),
                            )
                            .child(div().flex_1().min_w_0().child(Label::new(title).truncate()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(view) = &this.active_project_search {
                                    view.update(cx, |view, cx| {
                                        view.load_template(&entry, window, cx)
                                    });
                                }
                            })),
                    )
                    .when(saved, |row| {
                        row.child(
                            Button::new(("delete-template", index), label("Delete"))
                                .disabled(library.writing)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.persist(Some(name.clone()), window, cx)
                                })),
                        )
                    }),
            );
        }
        let mut footer = h_flex().gap_1();
        if panel.tab == TabKind::History {
            footer = footer.child(
                Button::new("clear-template-history", label("Clear")).on_click(cx.listener(
                    |_, _, _, cx| {
                        cx.default_global::<Library>().history.clear();
                        cx.refresh_windows();
                    },
                )),
            );
        }
        footer = footer.child(
            Label::new(label(
                "Constraints: $x:identifier$   $x:number$   $x:string$   $x:call$",
            ))
            .size(LabelSize::Small)
            .color(Color::Muted),
        );
        if pages > 1 {
            footer = footer
                .child(div().flex_1())
                .child(
                    IconButton::new("prev-templates", IconName::ChevronLeft)
                        .disabled(page == 0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change_panel(cx, |panel| panel.page = page.saturating_sub(1))
                        })),
                )
                .child(Label::new(format!("{} / {}", page + 1, pages)))
                .child(
                    IconButton::new("next-templates", IconName::ChevronRight)
                        .disabled(page + 1 >= pages)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change_panel(cx, |panel| panel.page = page + 1)
                        })),
                );
        }
        list.child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn examples_and_saved_templates_round_trip() -> anyhow::Result<()> {
        let mut saved = Saved::new();
        for (language, entry) in examples() {
            assert!(Editor::valid_code_template(&entry.1, entry.2.as_deref()));
            saved.insert(format!("{} {}", language, entry.0), entry);
        }
        saved.insert(
            "Find only".into(),
            (
                "test".into(),
                "test($x$)".into(),
                None,
                SearchOptions::REGEX.bits(),
            ),
        );
        assert_eq!(
            saved,
            serde_json::from_str::<Saved>(&serde_json::to_string(&saved)?)?
        );
        Ok(())
    }

    #[test]
    fn history_is_bounded_and_distinguishes_deletion_from_search() {
        let mut library = Library::default();
        for index in 0..25 {
            library.remember((index.to_string(), "f($x$)".into(), None, 0));
        }
        let entry = ("10".into(), "f($x$)".into(), None, 0);
        library.remember(entry.clone());
        assert_eq!(library.history.first(), Some(&entry));
        assert_eq!(library.history.len(), 20);
        assert_eq!(
            library
                .history
                .iter()
                .filter(|item| *item == &entry)
                .count(),
            1
        );
        library.remember(("10".into(), "f($x$)".into(), Some(String::new()), 0));
        assert_eq!(library.history.get(1), Some(&entry));
    }
}
