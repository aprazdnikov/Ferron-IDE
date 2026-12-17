use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Catalog {
    active: Option<String>,
    base: Profiles,
    named: BTreeMap<String, Profiles>,
    #[serde(default)]
    custom: Vec<rules::Rule>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    version: u32,
    name: String,
    profiles: Profiles,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= 64
        && !name.chars().any(char::is_control)
}

impl Catalog {
    #[cfg(test)]
    fn load(json: &str) -> anyhow::Result<Self> {
        let catalog: Self = serde_json::from_str(json)?;
        catalog.validate()?;
        Ok(catalog)
    }
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        let catalog = self;
        anyhow::ensure!(
            catalog
                .active
                .as_ref()
                .is_none_or(|name| catalog.named.contains_key(name))
                && catalog.named.keys().all(|name| valid_name(name)),
            "Invalid inspection catalog"
        );
        Ok(())
    }
    pub(super) fn legacy(json: &str) -> anyhow::Result<Self> {
        Ok(Self {
            base: serde_json::from_str(json)?,
            ..Self::default()
        })
    }
    pub(super) fn current(&self) -> &Profiles {
        self.active
            .as_ref()
            .and_then(|name| self.named.get(name))
            .unwrap_or(&self.base)
    }
    pub(super) fn current_mut(&mut self) -> &mut Profiles {
        self.active
            .as_ref()
            .and_then(|name| self.named.get_mut(name))
            .unwrap_or(&mut self.base)
    }
    fn insert(&mut self, name: String, profiles: Profiles) -> Result<(), &'static str> {
        if !valid_name(&name)
            || matches!(name.as_str(), "Default" | "По умолчанию")
            || self.named.contains_key(&name)
        {
            return Err("Enter a unique profile name (1–64 characters)");
        }
        self.named.insert(name.clone(), profiles);
        self.active = Some(name);
        Ok(())
    }
    fn export(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(&Transfer {
            version: 1,
            name: self.active.clone().unwrap_or_else(|| "Ferron".into()),
            profiles: self.current().clone(),
        })
    }
    fn import(&mut self, json: &str, name: String) -> Result<(), &'static str> {
        let invalid = "Invalid inspection profile JSON";
        let transfer: Transfer = serde_json::from_str(json).map_err(|_| invalid)?;
        if transfer.version != 1
            || transfer.profiles.iter().any(|(language, profile)| {
                language.trim().is_empty()
                    || profile.rules.keys().any(|source| source.trim().is_empty())
            })
        {
            return Err(invalid);
        }
        self.insert(
            if name.is_empty() { transfer.name } else { name },
            transfer.profiles,
        )
    }
}

pub struct Manager {
    pub(super) show_catalog: bool,
    pub(super) expanded: Option<(String, String, String)>,
    detected_only: bool,
    installed: BTreeSet<(String, String, String)>,
    _scan: Option<Task<()>>,
    changed_only: bool,
    search: Entity<Editor>,
    name: Entity<Editor>,
    source: Option<String>,
    deleting: Option<String>,
    notice: Option<(&'static str, Color)>,
    _subscription: Subscription,
}

fn filter(report: &mut Report, query: &str) {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return;
    }
    report.languages.retain(|language, rules| {
        if language.to_lowercase().contains(&query) {
            return true;
        }
        rules.retain(|(source, code), summary| {
            [source, code, &summary.message, &summary.description]
                .iter()
                .any(|value| value.to_lowercase().contains(&query))
        });
        !rules.is_empty()
    });
}

impl ProblemsPanel {
    fn scan_installed(root: String, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { rules::installed(&root) })
                .await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    if let Some(manager) = &mut this.manager {
                        match result {
                            Ok(installed) => manager.installed = installed,
                            Err(error) => {
                                log::warn!("Failed to scan ESLint rules: {error}");
                                manager.notice = Some(("Cannot read ESLint rules", Color::Error));
                            }
                        }
                        cx.notify();
                    }
                });
            }
        })
    }

    pub(in crate::ferron_problems) fn manager_button(&self, cx: &Context<Self>) -> AnyElement {
        let catalog = self.catalog(cx);
        let title = UiLanguage::label(cx, "Manage profiles");
        Button::new(
            "manage-inspections",
            catalog.active.as_ref().map_or_else(
                || title.to_owned(),
                |name| {
                    format!(
                        "{title} · {}",
                        if name.chars().count() > 20 {
                            format!("{}…", name.chars().take(19).collect::<String>())
                        } else {
                            name.clone()
                        }
                    )
                },
            ),
        )
        .toggle_state(self.manager.is_some())
        .on_click(cx.listener(|this, _, window, cx| {
            if this.manager.take().is_none() {
                let mut field = |title| {
                    cx.new(|cx| {
                        let mut editor = Editor::single_line(window, cx);
                        editor.set_placeholder_text(UiLanguage::label(cx, title), window, cx);
                        editor
                    })
                };
                let search = field("Search inspections");
                let name = field("New profile name");
                let subscription = cx.observe(&search, |_, _, cx| cx.notify());
                window.focus(&search.focus_handle(cx), cx);
                let scan = this
                    .inspection_root(cx)
                    .map(|root| Self::scan_installed(root, cx));
                this.manager = Some(Manager {
                    installed: Default::default(),
                    _scan: scan,
                    show_catalog: false,
                    expanded: None,
                    detected_only: false,
                    changed_only: false,
                    search,
                    name,
                    source: None,
                    deleting: None,
                    notice: None,
                    _subscription: subscription,
                });
            } else {
                window.focus(&this.focus, cx);
            }
            cx.notify();
        }))
        .into_any_element()
    }

    fn manage(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let mut catalog = self.catalog(cx).clone();
        let Some(manager) = &mut self.manager else {
            return;
        };
        manager.notice = None;
        let name = manager.name.read(cx).text(cx).trim().to_owned();

        let deleting = manager.deleting.take();
        if action == "Delete" && deleting != catalog.active {
            manager.deleting = catalog.active.clone();
            cx.notify();
            return;
        }
        let result = match action {
            "Duplicate" => catalog.insert(name, catalog.current().clone()),
            "Rename" => {
                let old = catalog.active.clone();
                catalog.insert(name, catalog.current().clone()).map(|()| {
                    if let Some(old) = old {
                        catalog.named.remove(&old);
                    }
                })
            }
            "Delete" => {
                if let Some(old) = catalog.active.take() {
                    catalog.named.remove(&old);
                }
                Ok(())
            }
            "Paste rules" => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                rules::merge(&catalog.custom, &text).map(|custom| catalog.custom = custom)
            }
            "Import JSON" => catalog.import(
                &cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default(),
                name,
            ),
            "Copy JSON" => match catalog.export() {
                Ok(json) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(json));
                    manager.notice = Some(("Profile copied", Color::Success));
                    cx.notify();
                    return;
                }
                Err(_) => Err("Cannot export inspection profile"),
            },
            _ => return,
        };
        if let Err(message) = result {
            manager.notice = Some((message, Color::Error));
            cx.notify();
            return;
        }
        if action != "Paste rules" {
            manager
                .name
                .update(cx, |editor, cx| editor.set_text("", window, cx));
        }
        self.save_catalog(catalog, window, cx);
    }

    pub(super) fn render_manager(
        &self,
        manager: &Manager,
        mut report: Report,
        cx: &Context<Self>,
    ) -> AnyElement {
        let label = |text| UiLanguage::label(cx, text);
        let store = cx.global::<Store>();
        let catalog = self.catalog(cx);
        let colors = cx.theme().colors();
        let field = |editor: Entity<Editor>| {
            div()
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .bg(colors.editor_background)
                .px_2()
                .py_0p5()
                .child(editor)
        };
        let mut tools = h_flex()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(div().w(px(190.)).child(field(manager.name.clone())));
        for action in ["Duplicate", "Rename", "Delete", "Import JSON", "Copy JSON"] {
            tools = tools.child(
                Button::new(
                    action,
                    label(
                        if action == "Delete"
                            && catalog.active.is_some()
                            && manager.deleting == catalog.active
                        {
                            "Confirm deletion"
                        } else {
                            action
                        },
                    ),
                )
                .disabled(
                    store.writing
                        || (catalog.active.is_none() && matches!(action, "Rename" | "Delete")),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.manage(action, window, cx))),
            );
        }
        let current_language = self
            .inspection_language
            .as_ref()
            .filter(|language| report.languages.contains_key(*language))
            .or_else(|| report.languages.keys().next())
            .cloned();
        tools = tools.child(div().flex_1());
        if manager.show_catalog {
            tools = tools.child(
                Button::new("paste-rules", label("Paste rules"))
                    .disabled(store.writing)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.manage("Paste rules", window, cx)),
                    ),
            );
        }
        tools = tools.child(
            Button::new("rule-catalog", label("Rule catalog"))
                .toggle_state(manager.show_catalog)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(manager) = &mut this.manager {
                        if !manager.show_catalog {
                            this.inspection_language = current_language.clone();
                        }
                        manager.show_catalog = !manager.show_catalog;
                        manager.changed_only = false;
                        manager.detected_only = false;
                        manager.expanded = None;
                        manager.source = None;
                        manager.notice = None;
                        cx.notify();
                    }
                })),
        );
        if manager.show_catalog {
            rules::populate(&mut report, &catalog.custom, UiLanguage::current(cx));
            let folder = self.inspection_root(cx);
            let detected = self
                .detected
                .iter()
                .filter(|(root, _, _, _)| folder.is_none() || root == &folder)
                .map(|(_, language, source, code)| (language.clone(), source.clone(), code.clone()))
                .collect::<BTreeSet<_>>();
            for (language, source, code) in detected.iter().chain(&manager.installed) {
                report
                    .languages
                    .entry(language.clone())
                    .or_default()
                    .entry((source.clone(), code.clone()))
                    .or_default();
            }
            if manager.detected_only {
                report.languages.retain(|language, entries| {
                    entries.retain(|(source, code), summary| {
                        summary.count > 0
                            || manager.installed.contains(&(
                                language.clone(),
                                source.clone(),
                                code.clone(),
                            ))
                            || detected.contains(&(language.clone(), source.clone(), code.clone()))
                    });
                    !entries.is_empty()
                });
            }
            if manager.changed_only {
                report.languages.retain(|language, entries| {
                    let profile = catalog.current().get(language);
                    entries.retain(|(source, code), _| {
                        profile
                            .and_then(|profile| profile.override_for(source, code))
                            .is_some()
                    });
                    !entries.is_empty()
                });
            }
        }
        if let Some((message, color)) = manager.notice {
            tools = tools.child(Label::new(label(message)).color(color));
        }
        let mut tree = v_flex()
            .id("inspection-tree")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .gap_0p5();
        for (index, name) in std::iter::once(None)
            .chain(catalog.named.keys().cloned().map(Some))
            .enumerate()
        {
            tree = tree.child(
                Button::new(
                    ("inspection-profile", index),
                    name.clone().unwrap_or_else(|| label("Default").into()),
                )
                .truncate(true)
                .toggle_state(name == catalog.active)
                .disabled(store.writing)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let mut catalog = this.catalog(cx).clone();
                    catalog.active = name.clone();
                    if let Some(manager) = &mut this.manager {
                        manager.deleting = None;
                        manager.notice = None;
                    }
                    this.save_catalog(catalog, window, cx);
                })),
            );
        }
        tree = tree.child(
            div()
                .my_1()
                .border_b_1()
                .border_color(colors.border_variant),
        );
        filter(&mut report, &manager.search.read(cx).text(cx));
        let selected = self
            .inspection_language
            .as_ref()
            .filter(|language| report.languages.contains_key(*language))
            .or_else(|| report.languages.keys().next())
            .cloned();
        for (index, (language, rules)) in report.languages.iter_mut().enumerate() {
            let expanded = selected.as_ref() == Some(language);
            let name = language.clone();
            let source = manager.source.as_ref().filter(|source| {
                self.inspection_language.as_ref() == Some(language)
                    && rules.keys().any(|(key, _)| key == *source)
            });
            tree = tree.child(
                Button::new(
                    ("inspection-group", index),
                    format!("{language}  {}", rules.len()),
                )
                .start_icon(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(IconSize::Small),
                )
                .toggle_state(expanded && source.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.inspection_language = Some(name.clone());
                    if let Some(manager) = &mut this.manager {
                        manager.source = None;
                    }
                    cx.notify();
                })),
            );
            if expanded {
                let mut sources = BTreeMap::new();
                for (key, _) in rules.keys() {
                    *sources.entry(key.clone()).or_insert(0usize) += 1;
                }
                for (index, (key, count)) in sources.into_iter().enumerate() {
                    let name = language.clone();
                    tree = tree.child(
                        div().pl_4().child(
                            Button::new(("inspection-source", index), format!("{key}  {count}"))
                                .toggle_state(source == Some(&key))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.inspection_language = Some(name.clone());
                                    if let Some(manager) = &mut this.manager {
                                        manager.source = Some(key.clone());
                                    }
                                    cx.notify();
                                })),
                        ),
                    );
                }
                if let Some(source) = source {
                    rules.retain(|(key, _), _| key == source);
                }
            }
        }
        let mut sidebar = v_flex()
            .w(px(206.))
            .flex_shrink_0()
            .h_full()
            .p_2()
            .gap_1()
            .border_r_1()
            .border_color(colors.border_variant)
            .child(field(manager.search.clone()))
            .when(manager.show_catalog, |sidebar| {
                sidebar.child(
                    Button::new("changed-rules", label("Overrides only"))
                        .toggle_state(manager.changed_only)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(manager) = &mut this.manager {
                                manager.changed_only = !manager.changed_only;
                                cx.notify();
                            }
                        })),
                )
            })
            .when(manager.show_catalog, |sidebar| {
                sidebar.child(
                    Button::new("detected-only", label("Detected rules"))
                        .toggle_state(manager.detected_only)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(manager) = &mut this.manager {
                                manager.detected_only = !manager.detected_only;
                                cx.notify();
                            }
                        })),
                )
            })
            .child(tree);
        if let Some(root) = self.inspection_root(cx) {
            let roots = self.inspection_roots(cx);
            if roots.len() > 1
                && let Some(index) = roots.iter().position(|path| path == &root)
            {
                let title = std::path::Path::new(&root)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&root);
                sidebar = sidebar.child(
                    Button::new(
                        "inspection-root",
                        format!("{} / {} · {title}  ›", index + 1, roots.len()),
                    )
                    .truncate(true)
                    .disabled(store.writing)
                    .tooltip(ui::Tooltip::text(root.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(next) = roots.get((index + 1) % roots.len()) {
                            this.inspection_folder = Some(next.clone());
                            this.inspection_language = None;
                            if let Some(manager) = &mut this.manager {
                                manager.installed.clear();
                                manager.source = None;
                                manager.expanded = None;
                                manager.notice = None;
                                manager.deleting = None;
                                manager._scan = Some(Self::scan_installed(next.clone(), cx));
                            }
                            cx.notify();
                        }
                    })),
                );
            }
            let scoped = store.state.projects.contains_key(&root);
            sidebar = sidebar.child(
                Button::new("scope", label("Project profile"))
                    .toggle_state(scoped)
                    .disabled(store.writing)
                    .tooltip(ui::Tooltip::text(root.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let mut state = cx.global::<Store>().state.clone();
                        if let Some(local) = state.projects.remove(&root) {
                            state.inactive.insert(root.clone(), local);
                        } else {
                            let local = state
                                .inactive
                                .remove(&root)
                                .unwrap_or_else(|| state.catalog.clone());
                            state.projects.insert(root.clone(), local);
                        }
                        if let Some(manager) = &mut this.manager {
                            manager.deleting = None;
                            manager.notice = None;
                        }
                        this.save_state(state, window, cx);
                    })),
            );
        }

        v_flex()
            .size_full()
            .child(tools)
            .child(
                h_flex().flex_1().min_h_0().child(sidebar).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.details(report, cx)),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migrate_copy_switch_and_reload() -> anyhow::Result<()> {
        let mut catalog =
            Catalog::legacy(r#"{"Rust":{"mode":"Strict","rules":{"rustc":{"unused":"Hidden"}}}}"#)?;
        assert!(
            catalog
                .insert("Team".into(), catalog.current().clone())
                .is_ok()
        );
        catalog.current_mut().clear();
        let mut restored = Catalog::load(&serde_json::to_string(&catalog)?)?;
        assert_eq!(restored.active.as_deref(), Some("Team"));
        assert!(restored.current().is_empty());
        restored.active = None;
        let rust = restored
            .current()
            .get("Rust")
            .ok_or_else(|| anyhow::anyhow!("lost legacy settings"))?;
        assert_eq!(rust.mode, Mode::Strict);
        assert_eq!(rust.override_for("rustc", "unused"), Some(Level::Hidden));
        assert!(Catalog::load(r#"{"active":"missing","base":{},"named":{}}"#).is_err());
        Ok(())
    }
    #[test]
    fn transfer_is_versioned_and_never_replaces_existing_profiles() -> anyhow::Result<()> {
        let mut catalog = Catalog::legacy(r#"{"Go":{"mode":"Errors","rules":{}}}"#)?;
        let json = catalog.export()?;
        assert!(catalog.import(&json, String::new()).is_ok());
        assert_eq!(
            catalog.current().get("Go").map(|profile| profile.mode),
            Some(Mode::Errors)
        );
        assert!(catalog.import(&json, String::new()).is_err());
        assert!(catalog.import(&json, "Alternative".into()).is_ok());
        for invalid in [
            "{}",
            r#"{"version":2,"name":"X","profiles":{}}"#,
            r#"{"version":1,"name":"X","profiles":{"Go":{"mode":"Unknown","rules":{}}}}"#,
        ] {
            assert!(catalog.import(invalid, String::new()).is_err());
        }
        assert_eq!(catalog.named.len(), 2);
        Ok(())
    }
    #[test]
    fn search_matches_language_source_code_and_message() {
        for query in ["rust", " RUSTC ", "UNUSED", "имя", "absent"] {
            let mut report = Report::default();
            report.languages.entry("Rust".into()).or_default().insert(
                ("rustc".into(), "unused".into()),
                RuleSummary {
                    message: "Имя переменной".into(),
                    ..Default::default()
                },
            );
            filter(&mut report, query);
            assert_eq!(report.languages.is_empty(), query == "absent");
        }
    }
}
