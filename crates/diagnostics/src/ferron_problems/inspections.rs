mod manager;
mod rules;
use super::*;
use db::kvp::KeyValueStore;
use manager::Catalog;
pub(super) use manager::Manager;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const KEY_V2: &str = "ferron.inspections.v2";
const KEY: &str = "ferron.inspections.v1";
type Profiles = BTreeMap<String, Profile>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Mode {
    #[default]
    Normal,
    Strict,
    Errors,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Level {
    Error,
    Warning,
    Hidden,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Profile {
    mode: Mode,
    rules: BTreeMap<String, BTreeMap<String, Level>>,
}

impl Profile {
    fn override_for(&self, source: &str, code: &str) -> Option<Level> {
        self.rules.get(source)?.get(code).copied()
    }

    fn level(&self, source: &str, code: &str, warning: bool) -> Level {
        self.override_for(source, code)
            .or_else(|| {
                rules::alias(source, code).and_then(|(name, id)| self.override_for(name, id))
            })
            .unwrap_or(match (self.mode, warning) {
                (_, false) | (Mode::Strict, true) => Level::Error,
                (Mode::Normal, true) => Level::Warning,
                (Mode::Errors, true) => Level::Hidden,
            })
    }

    fn set(&mut self, source: String, code: String, level: Option<Level>) {
        if let Some(level) = level {
            self.rules.entry(source).or_default().insert(code, level);
        } else if let Some(rules) = self.rules.get_mut(&source) {
            rules.remove(&code);
            if rules.is_empty() {
                self.rules.remove(&source);
            }
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct State {
    #[serde(flatten)]
    catalog: Catalog,
    #[serde(default)]
    projects: BTreeMap<String, Catalog>,
    #[serde(default)]
    inactive: BTreeMap<String, Catalog>,
}
impl State {
    fn resolve(&self, root: Option<&str>) -> &Catalog {
        root.and_then(|key| self.projects.get(key))
            .unwrap_or(&self.catalog)
    }
    fn load(json: &str) -> anyhow::Result<Self> {
        let state: Self = serde_json::from_str(json)?;
        state.catalog.validate()?;
        for catalog in state.projects.values().chain(state.inactive.values()) {
            catalog.validate()?;
        }
        Ok(state)
    }
}
#[derive(Default)]
struct Store {
    state: State,
    writing: bool,
    error: Option<String>,
}
impl Global for Store {}

pub(super) fn init(cx: &mut App) {
    if cx.try_global::<Store>().is_some() {
        return;
    }
    let mut store = Store::default();
    let database = KeyValueStore::global(cx);
    match database.read_kvp(KEY_V2).and_then(|json| match json {
        Some(json) => State::load(&json),
        None => Ok(State {
            catalog: Catalog::legacy(database.read_kvp(KEY)?.as_deref().unwrap_or("{}"))?,
            ..State::default()
        }),
    }) {
        Ok(state) => store.state = state,
        Err(error) => store.error = Some(error.to_string()),
    }
    if !store.state.catalog.current().is_empty() || !store.state.projects.is_empty() {
        publish(&store.state, cx);
    }
    cx.set_global(store);
}

fn publish(state: &State, cx: &mut App) {
    let filters = |profiles: Profiles| {
        profiles.into_iter().map(|(language, profile)| {
            (language, move |diagnostic: &language::Diagnostic| {
                let severity = diagnostic.severity;
                if severity > lsp::DiagnosticSeverity::WARNING {
                    return Some(severity);
                }
                let source = diagnostic.source.as_deref().unwrap_or("LSP");
                let code = diagnostic
                    .code
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                match profile.level(source, &code, severity == lsp::DiagnosticSeverity::WARNING) {
                    Level::Error => Some(lsp::DiagnosticSeverity::ERROR),
                    Level::Warning => Some(lsp::DiagnosticSeverity::WARNING),
                    Level::Hidden => None,
                }
            })
        })
    };
    language::DiagnosticPresentation::install_scoped(
        cx,
        filters(state.catalog.current().clone()),
        state
            .projects
            .iter()
            .map(|(root, catalog)| (root.clone(), filters(catalog.current().clone()))),
    );
}

#[derive(Default)]
pub(super) struct Report {
    languages: BTreeMap<String, BTreeMap<(String, String), RuleSummary>>,
    pub(super) hidden: usize,
}
#[derive(Default)]
struct RuleSummary {
    count: usize,
    message: String,
    description: String,
    level: Option<Level>,
}
impl Report {
    pub(super) fn add(
        &mut self,
        language: &str,
        diagnostic: &language::Diagnostic,
        collect_rules: bool,
        root: Option<&str>,
        cx: &App,
    ) -> Option<bool> {
        let warning = diagnostic.severity == lsp::DiagnosticSeverity::WARNING;
        let profile = cx
            .global::<Store>()
            .state
            .resolve(root)
            .current()
            .get(language);
        if !collect_rules && profile.is_none() {
            return Some(warning);
        }
        let source = diagnostic.source.as_deref().unwrap_or("LSP");
        let code = diagnostic
            .code
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        let level = profile.map_or(
            if warning {
                Level::Warning
            } else {
                Level::Error
            },
            |profile| profile.level(source, &code, warning),
        );
        if collect_rules {
            let rule = self
                .languages
                .entry(language.to_owned())
                .or_default()
                .entry((source.to_owned(), code))
                .or_default();
            if rule.count == 0 {
                rule.message = diagnostic
                    .message
                    .as_str()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                rule.level = Some(level);
            } else if rule.level != Some(level) {
                rule.level = None;
            }
            rule.count += 1;
        }
        if level == Level::Hidden {
            self.hidden += 1;
        }
        match level {
            Level::Error => Some(false),
            Level::Warning => Some(true),
            Level::Hidden => None,
        }
    }
}

impl ProblemsPanel {
    fn inspection_roots(&self, cx: &App) -> Vec<String> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .filter_map(|tree| {
                let tree = tree.read(cx);
                if !tree.is_local() || tree.is_single_file() {
                    return None;
                }
                Some(tree.abs_path().to_str()?.to_owned())
            })
            .collect()
    }
    pub(super) fn inspection_root(&self, cx: &App) -> Option<String> {
        let roots = self.inspection_roots(cx);
        self.inspection_folder
            .as_ref()
            .filter(|root| roots.contains(root))
            .or_else(|| roots.first())
            .cloned()
    }
    fn catalog<'a>(&self, cx: &'a App) -> &'a Catalog {
        cx.global::<Store>()
            .state
            .resolve(self.inspection_root(cx).as_deref())
    }

    fn configure(
        &self,
        language: &str,
        edit: impl FnOnce(&mut Profile),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut catalog = self.catalog(cx).clone();
        let profiles = catalog.current_mut();
        let profile = profiles.entry(language.to_owned()).or_default();
        edit(profile);
        if profile.mode == Mode::Normal && profile.rules.is_empty() {
            profiles.remove(language);
        }
        self.save_catalog(catalog, window, cx);
    }

    fn save_catalog(&self, catalog: Catalog, window: &mut Window, cx: &mut Context<Self>) {
        let mut state = cx.global::<Store>().state.clone();
        if let Some(local) = self
            .inspection_root(cx)
            .and_then(|root| state.projects.get_mut(&root))
        {
            *local = catalog;
        } else {
            state.catalog = catalog;
        }
        self.save_state(state, window, cx);
    }
    fn save_state(&self, state: State, window: &mut Window, cx: &mut Context<Self>) {
        let store = cx.global_mut::<Store>();
        if store.writing || store.error.is_some() {
            return;
        }
        store.writing = true;
        cx.notify();
        let db = KeyValueStore::global(cx);
        cx.spawn(async move |_, cx| {
            let result = async {
                db.write_kvp(KEY_V2.into(), serde_json::to_string(&state)?)
                    .await
            }
            .await;
            cx.update(|cx| {
                let store = cx.global_mut::<Store>();
                store.writing = false;
                if result.is_ok() {
                    publish(&state, cx);
                    cx.global_mut::<Store>().state = state;
                }
                cx.refresh_windows();
            });
            result
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    pub(super) fn inspections(&self, mut report: Report, cx: &Context<Self>) -> AnyElement {
        let store = cx.global::<Store>();
        if let Some(error) = &store.error {
            return Label::new(error.clone())
                .color(Color::Error)
                .into_any_element();
        }
        for (language, profile) in self.catalog(cx).current() {
            let rules = report.languages.entry(language.clone()).or_default();
            for (source, codes) in &profile.rules {
                for code in codes.keys() {
                    rules.entry((source.clone(), code.clone())).or_default();
                }
            }
        }
        if let Some(manager) = &self.manager {
            return self.render_manager(manager, report, cx);
        }
        self.details(report, cx)
    }

    fn details(&self, mut report: Report, cx: &Context<Self>) -> AnyElement {
        let label = |text| UiLanguage::label(cx, text);
        let store = cx.global::<Store>();
        let Some(language) = self
            .inspection_language
            .as_ref()
            .filter(|language| report.languages.contains_key(*language))
            .or_else(|| report.languages.keys().next())
            .cloned()
        else {
            return v_flex()
                .size_full()
                .justify_center()
                .items_center()
                .child(
                    Label::new(label(if self.manager.is_some() {
                        "No matches"
                    } else {
                        "No language server diagnostics yet"
                    }))
                    .color(Color::Muted),
                )
                .into_any_element();
        };
        let profile = self
            .catalog(cx)
            .current()
            .get(&language)
            .cloned()
            .unwrap_or_default();
        let mut header = h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .flex_wrap()
            .bg(cx.theme().colors().element_background);
        if self.manager.is_none() {
            for (index, name) in report.languages.keys().cloned().enumerate() {
                header = header.child(
                    Button::new(("inspection-language", index), name.clone())
                        .toggle_state(name == language)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.inspection_language = Some(name.clone());
                            cx.notify();
                        })),
                );
            }
        }
        header = header.child(div().w_3()).child(
            Label::new(if self.manager.is_some() {
                language.clone()
            } else {
                label("Inspection profile").to_owned()
            })
            .color(Color::Muted),
        );
        for (mode, title) in [
            (Mode::Normal, "Default"),
            (Mode::Strict, "Strict"),
            (Mode::Errors, "Errors only"),
        ] {
            let language = language.clone();
            header = header.child(
                Button::new(title, label(title))
                    .toggle_state(profile.mode == mode)
                    .disabled(store.writing)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.configure(&language, |profile| profile.mode = mode, window, cx)
                    })),
            );
        }
        let reset = language.clone();
        header = header.child(div().flex_1()).child(
            Button::new("reset-inspections", label("Reset"))
                .disabled(store.writing)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.configure(&reset, |profile| *profile = Profile::default(), window, cx)
                })),
        );
        let mut list = v_flex()
            .id("inspection-rules")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (index, ((source, code), summary)) in report
            .languages
            .remove(&language)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let current = profile.override_for(&source, &code);
            let name = if code.is_empty() {
                label("Uncoded diagnostics")
            } else {
                &code
            };
            let example = self
                .manager
                .as_ref()
                .filter(|manager| manager.show_catalog)
                .and_then(|_| rules::example(&language, &source, &code));
            let key = (language.clone(), source.clone(), code.clone());
            let expanded = self
                .manager
                .as_ref()
                .and_then(|manager| manager.expanded.as_ref())
                == Some(&key);
            let mut row = h_flex()
                .flex_wrap()
                .gap_1()
                .px_2()
                .py_1()
                .hover(|row| row.bg(cx.theme().colors().element_hover))
                .when(example.is_some(), |row| {
                    row.child(
                        Button::new(("show-example", index), if expanded { "▾" } else { "▸" })
                            .tooltip(ui::Tooltip::text(label("Code example")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(manager) = &mut this.manager {
                                    manager.expanded = (!expanded).then(|| key.clone());
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(
                    div()
                        .w_4()
                        .when_some(summary.level.or(current), |row, level| {
                            let (icon, color) = match level {
                                Level::Warning => (IconName::Warning, Color::Warning),
                                Level::Error => (IconName::XCircle, Color::Error),
                                Level::Hidden => (IconName::Dash, Color::Muted),
                            };
                            row.child(Icon::new(icon).size(IconSize::Small).color(color))
                        }),
                )
                .child(
                    div()
                        .w_32()
                        .child(Label::new(source.clone()).color(Color::Muted).truncate()),
                )
                .child(
                    div()
                        .id(("inspection-info", index))
                        .flex_1()
                        .min_w_24()
                        .overflow_hidden()
                        .tooltip(ui::Tooltip::text(format!(
                            "{source} · {name}  {}",
                            if summary.description.is_empty() {
                                &summary.message
                            } else {
                                &summary.description
                            }
                        )))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Label::new(name.to_owned()).truncate())
                                .child(
                                    Label::new(if summary.message.is_empty() {
                                        summary.description
                                    } else {
                                        summary.message
                                    })
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                                ),
                        ),
                )
                .child(Label::new(summary.count.to_string()).color(Color::Muted))
                .child(div().w_2());
            for (level, title) in [
                (None, "Default"),
                (Some(Level::Error), "Error"),
                (Some(Level::Warning), "Warning"),
                (Some(Level::Hidden), "Off"),
            ] {
                let (language, source, code) = (language.clone(), source.clone(), code.clone());
                row = row.child(
                    Button::new((title, index), label(title))
                        .toggle_state(current == level)
                        .disabled(store.writing)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.configure(
                                &language,
                                |profile| profile.set(source.clone(), code.clone(), level),
                                window,
                                cx,
                            )
                        })),
                );
            }
            list = list.child(row);
            if expanded && let Some((before, after)) = example {
                let snippet = |title, code: &'static str, color| {
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(Label::new(label(title)).size(LabelSize::Small).color(color))
                        .child(div().font_buffer(cx).text_sm().child(code))
                };
                list = list.child(
                    h_flex()
                        .items_start()
                        .bg(cx.theme().colors().editor_background)
                        .px_4()
                        .py_2()
                        .gap_3()
                        .child(snippet("Problematic code", before, Color::Error))
                        .child(snippet("Suggested fix", after, Color::Success)),
                );
            }
        }
        v_flex()
            .size_full()
            .child(header)
            .child(list)
            .child(
                div().px_2().py_1().child(
                    Label::new(label(
                        "Severity changes apply to the editor and Problems list",
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_settings_are_isolated_and_backward_compatible() -> anyhow::Result<()> {
        let mut state = State::load(
            r#"{"active":null,"base":{"Rust":{"mode":"Strict","rules":{}}},"named":{}}"#,
        )?;
        let mut local = state.catalog.clone();
        local.current_mut().clear();
        state.projects.insert("/work".into(), local);
        let restored = State::load(&serde_json::to_string(&state)?)?;
        assert!(restored.resolve(Some("/work")).current().is_empty());
        for root in [None, Some("/work2"), Some("/work/nested")] {
            assert_eq!(
                restored
                    .resolve(root)
                    .current()
                    .get("Rust")
                    .map(|profile| profile.mode),
                Some(Mode::Strict)
            );
        }
        Ok(())
    }
    #[test]
    fn live_identifiers_use_builtin_levels_and_examples() -> anyhow::Result<()> {
        let mut profile = Profile::default();
        for (language, source, code) in [
            ("TypeScript", "typescript", "2304"),
            ("Kotlin", "Kotlin", "UNRESOLVED_REFERENCE"),
            ("Rust", "clippy", "needless_return"),
        ] {
            let Some((provider, id)) = rules::alias(source, code) else {
                anyhow::bail!("missing alias")
            };
            profile.set(provider.into(), id.into(), Some(Level::Hidden));
            assert_eq!(profile.level(source, code, true), Level::Hidden);
            assert!(rules::example(language, source, code).is_some());
            profile.set(source.into(), code.into(), Some(Level::Error));
            assert_eq!(profile.level(source, code, true), Level::Error);
        }
        Ok(())
    }

    #[test]
    fn overrides_are_scoped_and_survive_reload() -> anyhow::Result<()> {
        let mut profile = Profile::default();
        assert_eq!(profile.level("rustc", "unused", true), Level::Warning);
        profile.mode = Mode::Strict;
        assert_eq!(profile.level("rustc", "unused", true), Level::Error);
        profile.set("rustc".into(), "unused".into(), Some(Level::Hidden));
        assert_eq!(profile.level("clippy", "unused", true), Level::Error);
        let data = serde_json::to_string(&Profiles::from([("Rust".into(), profile)]))?;
        let mut profiles: Profiles = serde_json::from_str(&data)?;
        assert!(!profiles.contains_key("Python"));
        let Some(profile) = profiles.get_mut("Rust") else {
            anyhow::bail!("missing profile")
        };
        assert_eq!(profile.level("rustc", "unused", true), Level::Hidden);
        profile.set("rustc".into(), "unused".into(), None);
        assert!(profile.rules.is_empty());
        profile.mode = Mode::Errors;
        assert_eq!(profile.level("rustc", "unused", true), Level::Hidden);
        assert_eq!(profile.level("rustc", "unused", false), Level::Error);
        profile.set("rustc".into(), "unused".into(), Some(Level::Warning));
        assert_eq!(profile.level("rustc", "unused", false), Level::Warning);
        Ok(())
    }
}
