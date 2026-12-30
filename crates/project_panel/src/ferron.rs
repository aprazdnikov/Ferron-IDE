use super::*;
use settings::UiLanguage;
use ui::DropdownMenu;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    #[default]
    Project,
    Packages,
    Files,
}

impl View {
    fn title(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Packages => "Packages",
            Self::Files => "Project Files",
        }
    }

    pub(super) fn fold(self, configured: bool) -> bool {
        self == Self::Packages || (self == Self::Project && configured)
    }

    pub(super) fn visible(self, entry: &Entry) -> bool {
        if self != Self::Packages || entry.path.is_empty() {
            return true;
        }
        if entry.is_dir() {
            return !matches!(
                entry.path.file_name(),
                Some(
                    "node_modules"
                        | "target"
                        | "__pycache__"
                        | ".venv"
                        | ".gradle"
                        | ".git"
                        | "dist"
                        | "build"
                )
            );
        }
        matches!(
            entry.path.extension(),
            Some(
                "java"
                    | "kt"
                    | "kts"
                    | "scala"
                    | "go"
                    | "py"
                    | "pyi"
                    | "rs"
                    | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "mjs"
                    | "cjs"
                    | "c"
                    | "h"
                    | "cpp"
                    | "hpp"
                    | "cs"
                    | "php"
                    | "rb"
                    | "swift"
                    | "vue"
                    | "svelte"
            )
        )
    }
}

const GROUPS_PER_PAGE: usize = 10;
const VISIBLE_ROWS: usize = 50;

struct DependencyGroup {
    entry: ProjectEntryId,
    title: String,
    items: Vec<String>,
    total: usize,
}

#[derive(Default)]
pub(super) struct Panel {
    pub view: View,
    dependencies: Option<Vec<DependencyGroup>>,
    total_groups: usize,
    suspended: bool,
    query: Option<Task<()>>,
    page: usize,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Template {
    Java,
    Kotlin,
    Python,
    TypeScript,
    Rust,
    Go,
}

impl Template {
    fn details(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Java => ("Java Class", "NewClass", "java"),
            Self::Kotlin => ("Kotlin Class", "NewClass", "kt"),
            Self::Python => ("Python Class", "NewClass", "py"),
            Self::TypeScript => ("TypeScript Class", "NewClass", "ts"),
            Self::Rust => ("Rust Module", "module", "rs"),
            Self::Go => ("Go File", "main", "go"),
        }
    }

    fn identifier(name: &str) -> bool {
        name.starts_with(|character: char| character.is_alphabetic() || character == '_')
            && name
                .chars()
                .all(|character| character.is_alphanumeric() || character == '_')
            && !matches!(
                name,
                "class"
                    | "interface"
                    | "enum"
                    | "package"
                    | "public"
                    | "private"
                    | "static"
                    | "void"
                    | "import"
                    | "fun"
                    | "val"
                    | "var"
                    | "object"
                    | "true"
                    | "false"
                    | "null"
                    | "def"
                    | "None"
                    | "if"
                    | "else"
                    | "for"
                    | "while"
                    | "return"
                    | "new"
                    | "this"
                    | "super"
                    | "extends"
                    | "export"
                    | "default"
                    | "_"
            )
    }

    pub(super) fn filename(self, input: &str) -> Option<String> {
        let extension = self.details().2;
        let name = input
            .strip_suffix(&format!(".{extension}"))
            .unwrap_or(input);
        Self::identifier(name).then(|| format!("{name}.{extension}"))
    }

    pub(super) fn content(self, directory: &RelPath, filename: &RelPath) -> Vec<u8> {
        let name = filename.file_stem().unwrap_or_default();
        let package = || {
            let path = directory.as_unix_str();
            let parts = path.split('/').collect::<Vec<_>>();
            let Some(index) = parts.windows(3).rposition(|segment| {
                segment[0] == "src"
                    && matches!(segment[1], "main" | "test")
                    && matches!(segment[2], "java" | "kotlin")
            }) else {
                return String::new();
            };
            let segments = &parts[index + 3..];
            if segments.is_empty() || !segments.iter().all(|part| Self::identifier(part)) {
                return String::new();
            }
            format!(
                "package {}{}\n\n",
                segments.join("."),
                if matches!(self, Self::Java) { ";" } else { "" }
            )
        };
        match self {
            Self::Java => format!("{}public class {name} {{\n}}\n", package()),
            Self::Kotlin => format!("{}class {name} {{\n}}\n", package()),
            Self::Python => format!("class {name}:\n    pass\n"),
            Self::TypeScript => format!("export class {name} {{\n}}\n"),
            Self::Rust => format!("//! {name}\n"),
            Self::Go => {
                let package = directory
                    .file_name()
                    .filter(|name| Self::identifier(name))
                    .unwrap_or("main");
                format!("package {package}\n")
            }
        }
        .into_bytes()
    }
}

pub(super) fn create_source(
    tree: Entity<Worktree>,
    path: Arc<RelPath>,
    content: Vec<u8>,
    fs: Arc<dyn Fs>,
    cx: &mut Context<ProjectPanel>,
) -> Task<Result<CreatedEntry>> {
    let absolute = tree.read(cx).absolutize(&path);
    cx.spawn(async move |_, cx| {
        // Excluded files and files missed by the watcher are absent from the tree.
        fs.create_file(&absolute, fs::CreateOptions::default())
            .await?;
        tree.update(cx, |tree, cx| {
            tree.create_entry(path, false, Some(content), cx)
        })
        .await
    })
}

pub(super) fn templates(
    mut menu: ContextMenu,
    panel: &WeakEntity<ProjectPanel>,
    cx: &App,
) -> ContextMenu {
    use Template::*;
    for template in [Java, Kotlin, Python, TypeScript, Rust, Go] {
        let panel = panel.clone();
        menu = menu.entry(
            UiLanguage::label(cx, template.details().0),
            None,
            move |window, cx| {
                panel
                    .update(cx, |panel, cx| panel.start_template(template, window, cx))
                    .log_err();
            },
        );
    }
    menu
}

impl ProjectPanel {
    pub(super) fn start_template(
        &mut self,
        template: Template,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.edit_state.is_some() {
            return;
        }
        self.add_entry_with_template(false, Some(template), window, cx);
        if self.state.edit_state.is_some() {
            let (_, name, extension) = template.details();
            self.filename_editor.update(cx, |editor, cx| {
                editor.set_text(format!("{name}.{extension}"), window, cx);
                editor.change_selections(Default::default(), window, cx, |selections| {
                    selections.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(name.len())])
                });
            });
        }
    }

    pub(super) fn switch_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.edit_state.is_some() || self.ferron.view == view {
            return;
        }
        self.ferron.view = view;
        self.marked_entries.clear();
        self.selection = None;
        self.state.unfolded_dir_ids.clear();
        self.update_visible_entries(None, false, false, window, cx);
        cx.notify();
    }

    pub(super) fn ferron_toolbar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let owner = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, cx| {
            for view in [View::Project, View::Packages, View::Files] {
                let owner = owner.clone();
                menu = menu.entry(
                    UiLanguage::label(cx, view.title()),
                    None,
                    move |window, cx| {
                        owner
                            .update(cx, |panel, cx| panel.switch_view(view, window, cx))
                            .log_err();
                    },
                );
            }
            menu
        });
        let language = UiLanguage::current(cx);
        let mut column = v_flex()
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .px_1()
                    .py_1()
                    .justify_between()
                    .child(DropdownMenu::new(
                        "tree-view",
                        language.translate(self.ferron.view.title()),
                        menu,
                    ))
                    .when(self.project.read(cx).is_local(), |row| {
                        row.child(
                            IconButton::new("dependencies", IconName::Blocks)
                                .toggle_state(self.ferron.dependencies.is_some())
                                .tooltip(Tooltip::text(language.translate("Dependencies")))
                                .on_click(
                                    cx.listener(|panel, _, _, cx| panel.toggle_dependencies(cx)),
                                ),
                        )
                    }),
            );
        if let Some(groups) = &self.ferron.dependencies {
            let mut list = v_flex()
                .id("dependency-list")
                .max_h(rems(14.))
                .overflow_y_scroll()
                .px_2()
                .pb_1()
                .child(
                    Button::new("manage-packages", language.translate("Manage packages…"))
                        .full_width()
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.toggle_dependencies(cx);
                            panel.focus_handle.dispatch_action(
                                &workspace::ferron::ManagePackages,
                                window,
                                cx,
                            );
                        })),
                );
            if groups.is_empty() {
                list = list.child(
                    Label::new(language.translate(if self.ferron.query.is_some() {
                        "Reading dependencies…"
                    } else {
                        "No supported manifests"
                    }))
                    .size(LabelSize::Small),
                );
            }
            let pages = self.ferron.total_groups.div_ceil(GROUPS_PER_PAGE);
            let page = self.ferron.page;
            if pages > 1 {
                list = list.child(
                    h_flex()
                        .justify_between()
                        .child(
                            Button::new("previous-manifests", "‹")
                                .disabled(page == 0)
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    panel
                                        .load_dependencies(panel.ferron.page.saturating_sub(1), cx);
                                })),
                        )
                        .child(Label::new(format!("{} / {pages}", page + 1)).size(LabelSize::Small))
                        .child(
                            Button::new("next-manifests", "›")
                                .disabled(page + 1 >= pages)
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    panel.load_dependencies((page + 1).min(pages - 1), cx);
                                })),
                        ),
                );
            }
            for (index, group) in groups.iter().enumerate() {
                let DependencyGroup {
                    entry,
                    title,
                    items,
                    total,
                } = group;
                let entry = *entry;
                list = list.child(Button::new(("manifest", index), title.clone()).on_click(
                    cx.listener(move |panel, _, _, cx| panel.open_entry(entry, true, false, cx)),
                ));
                if items.is_empty() {
                    list = list.child(
                        Label::new(language.translate("No dependencies found"))
                            .size(LabelSize::Small),
                    );
                }
                for (row, item) in items.iter().enumerate() {
                    list = list.child(
                        div()
                            .id(("dependency", index * VISIBLE_ROWS + row))
                            .tooltip(Tooltip::text(item.clone()))
                            .child(
                                Label::new(dependency_label(item))
                                    .size(LabelSize::Small)
                                    .truncate(),
                            ),
                    );
                }
                if *total > VISIBLE_ROWS {
                    list = list.child(
                        Label::new(format!("… +{}", total - VISIBLE_ROWS))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    );
                }
            }
            column = column.child(list);
        }
        column
    }

    pub(super) fn dependencies_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active && self.ferron.suspended {
            self.load_dependencies(self.ferron.page, cx);
        } else if !active && self.ferron.dependencies.take().is_some() {
            self.ferron.query = None;
            self.ferron.suspended = true;
        }
    }

    pub(super) fn refresh_dependencies(&mut self, cx: &mut Context<Self>) {
        if self.ferron.dependencies.is_some() {
            self.load_dependencies(self.ferron.page, cx);
        }
    }

    fn toggle_dependencies(&mut self, cx: &mut Context<Self>) {
        if self.ferron.dependencies.take().is_some() {
            self.ferron.query = None;
            cx.notify();
        } else {
            self.load_dependencies(0, cx);
        }
    }

    fn load_dependencies(&mut self, page: usize, cx: &mut Context<Self>) {
        self.ferron.suspended = false;
        self.ferron.page = page;
        self.ferron.total_groups = 0;
        let trees = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).snapshot())
            .collect::<Vec<_>>();
        let mut history = self
            .workspace
            .upgrade()
            .and_then(|workspace| {
                cx.try_global::<workspace::ferron::DependencyHistory>()
                    .map(|provider| (provider.0)(workspace.read(cx), cx))
            })
            .unwrap_or_default();
        let fs = self.fs.clone();
        let language = UiLanguage::current(cx);
        self.ferron.dependencies = Some(Vec::new());
        let load = cx.background_spawn(async move {
            let mut groups = Vec::new();
            let mut total_groups = 0;
            let mut visible = || {
                let current = total_groups / GROUPS_PER_PAGE;
                total_groups += 1;
                current == page
            };
            for tree in trees {
                for file in tree.entries(false, 0) {
                    if !file.kind.is_file()
                        || file.is_external
                        || file.is_fifo
                        || file.canonical_path.is_some()
                    {
                        continue;
                    }
                    let Some(name) = file.path.file_name().and_then(|name| {
                        MANIFESTS.into_iter().find(|candidate| *candidate == name)
                    }) else {
                        continue;
                    };
                    if file.path.as_unix_str().split('/').any(|part| {
                        matches!(
                            part,
                            "node_modules"
                                | "target"
                                | ".venv"
                                | "vendor"
                                | ".yarn"
                                | ".gradle"
                                | ".git"
                        )
                    }) {
                        continue;
                    }
                    let path = tree.absolutize(&file.path);
                    let entry = file.id;
                    if visible() {
                        let result = async {
                            anyhow::ensure!(
                                file.size <= 1024 * 1024,
                                "{}",
                                language.translate("Manifest too large")
                            );
                            dependencies(name, &fs.load(&path).await?)
                        }
                        .await;
                        let items = result.unwrap_or_else(|error| vec![error.to_string()]);
                        groups.push(DependencyGroup {
                            entry,
                            title: format!("{}/{}", tree.root_name_str(), file.path.as_unix_str()),
                            total: items.len(),
                            items: items.into_iter().take(VISIBLE_ROWS).collect(),
                        });
                    }
                    let manifest = match name {
                        "build.gradle.kts" => "build.gradle",
                        "requirements.txt" => "pyproject.toml",
                        _ => name,
                    };
                    if let Some(parent) = path.parent()
                        && let Some(report) = history.remove(&(parent.to_path_buf(), manifest))
                        && !report.paths.is_empty()
                        && visible()
                    {
                        let paths = report.paths;
                        groups.push(DependencyGroup {
                            entry,
                            title: format!(
                                "{} · {} · {}",
                                language.translate(if report.stale {
                                    "Stale report"
                                } else {
                                    "Build"
                                }),
                                language.translate("Dependency tree"),
                                paths.len()
                            ),
                            total: paths.len(),
                            items: paths
                                .iter()
                                .take(VISIBLE_ROWS)
                                .map(|path| path.to_string())
                                .collect(),
                        });
                    }
                }
            }
            (groups, total_groups)
        });
        self.ferron.query = Some(cx.spawn(async move |panel, cx| {
            let (groups, total_groups) = load.await;
            panel
                .update(cx, |panel, cx| {
                    let last = total_groups.div_ceil(GROUPS_PER_PAGE).saturating_sub(1);
                    if page > last {
                        panel.load_dependencies(last, cx);
                        return;
                    }
                    panel.ferron.total_groups = total_groups;
                    panel.ferron.dependencies = Some(groups);
                    panel.ferron.query = None;
                    cx.notify();
                })
                .log_err();
        }));
        cx.notify();
    }
}

const MANIFESTS: [&str; 8] = [
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "requirements.txt",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
];

fn dependency_label(path: &str) -> String {
    path.split(" → ")
        .map(|part| {
            if let Some((package, location)) = part.rsplit_once(" (")
                && location.ends_with(')')
                && (location.starts_with('/') || location.contains(":\\"))
            {
                package
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

fn dependencies(name: &str, text: &str) -> Result<Vec<String>> {
    let mut items = BTreeSet::new();
    match name {
        "package.json" => {
            let value: serde_json::Value = serde_json::from_str(text)?;
            for key in [
                "dependencies",
                "devDependencies",
                "optionalDependencies",
                "peerDependencies",
            ] {
                if let Some(table) = value.get(key).and_then(|value| value.as_object()) {
                    items.extend(table.keys().cloned());
                }
            }
        }
        "Cargo.toml" | "pyproject.toml" => {
            let value: toml::Value = toml::from_str(text)?;
            for section in [
                Some(&value),
                value.get("workspace"),
                value.get("tool").and_then(|tool| tool.get("poetry")),
                value.get("project"),
            ]
            .into_iter()
            .flatten()
            {
                for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(group) = section.get(key) {
                        if let Some(table) = group.as_table() {
                            items.extend(table.keys().cloned());
                        }
                        if let Some(array) = group.as_array() {
                            items.extend(
                                array
                                    .iter()
                                    .filter_map(|value| value.as_str())
                                    .filter_map(requirement),
                            );
                        }
                    }
                }
            }
        }
        "requirements.txt" => items.extend(text.lines().filter_map(requirement)),
        "go.mod" => {
            let mut block = false;
            for line in text.lines().map(str::trim) {
                if line == "require (" {
                    block = true;
                } else if line == ")" {
                    block = false;
                } else if let Some(line) = line
                    .strip_prefix("require ")
                    .or_else(|| block.then_some(line))
                    && let Some(module) = line.split_whitespace().next()
                    && !module.starts_with("//")
                {
                    items.insert(module.to_owned());
                }
            }
        }
        "pom.xml" => {
            for part in text.split("<dependency>").skip(1) {
                if let Some((body, _)) = part.split_once("</dependency>") {
                    let tag = |name: &str| {
                        body.split_once(&format!("<{name}>"))?
                            .1
                            .split_once(&format!("</{name}>"))
                            .map(|(text, _)| text.trim())
                    };
                    if let (Some(group), Some(artifact)) = (tag("groupId"), tag("artifactId")) {
                        items.insert(format!("{group}:{artifact}"));
                    }
                }
            }
        }
        _ => {
            for line in text.lines().map(str::trim) {
                if [
                    "implementation",
                    "api",
                    "compileOnly",
                    "runtimeOnly",
                    "testImplementation",
                    "testRuntimeOnly",
                ]
                .contains(&line.split(['(', ' ']).next().unwrap_or_default())
                    && let Some(coordinate) = line.split(['"', '\'']).nth(1)
                    && coordinate.contains(':')
                {
                    items.insert(coordinate.split(':').take(2).join(":"));
                }
            }
        }
    }
    Ok(items.into_iter().collect())
}

fn requirement(line: &str) -> Option<String> {
    let line = line.trim();
    let name = line
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        .next()?;
    (!name.is_empty() && !name.starts_with(['-', '.']) && !line.contains("://"))
        .then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use util::rel_path::rel_path;

    #[gpui::test(iterations = 3)]
    async fn dependency_pages_suspend_and_restore(cx: &mut gpui::TestAppContext) {
        crate::project_panel_tests::init_test(cx);
        let fs = project::FakeFs::new(cx.executor());
        let packages = (0..80)
            .map(|i| (format!("library-{i}"), "1"))
            .collect::<std::collections::BTreeMap<_, _>>();
        let manifest = serde_json::json!({"dependencies": packages}).to_string();
        let tree = (0..12)
            .map(|i| {
                (
                    format!("module{i}"),
                    serde_json::json!({"package.json": manifest}),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        fs.insert_tree("/root", serde_json::Value::Object(tree))
            .await;
        let project = Project::test(fs, ["/root".as_ref()], cx).await;
        let window = cx.add_window(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = window
            .read_with(cx, |mw, _| mw.workspace().clone())
            .expect("test window is open");
        let cx = &mut gpui::VisualTestContext::from_window(window.into(), cx);
        let panel = workspace.update_in(cx, ProjectPanel::new);
        cx.run_until_parked();
        panel.update(cx, |panel, cx| panel.toggle_dependencies(cx));
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            assert_eq!(panel.ferron.total_groups, 12);
            let first = panel.ferron.dependencies.as_deref().unwrap_or_default();
            assert_eq!(first.len(), GROUPS_PER_PAGE);
            assert!(
                first
                    .iter()
                    .all(|group| group.items.len() == VISIBLE_ROWS && group.total == 80)
            );
        });
        workspace.update(cx, |_, cx| {
            cx.set_global(workspace::ferron::DependencyHistory(|workspace, cx| {
                let mut reports = workspace::ferron::DependencyPaths::new();
                for tree in workspace.visible_worktrees(cx) {
                    reports.insert(
                        (tree.read(cx).abs_path().join("module0"), "package.json"),
                        workspace::ferron::DependencyReport {
                            paths: vec![Arc::from("a → b")],
                            stale: true,
                        },
                    );
                }
                reports
            }));
            cx.emit(workspace::ferron::DependencyReportsChanged);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.ferron.total_groups, 13);
            let groups = panel.ferron.dependencies.as_deref().unwrap_or_default();
            assert!(groups.iter().any(|group| group.items == ["a → b"]));
            panel.load_dependencies(1, cx);
            panel.dependencies_active(false, cx);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert!(panel.ferron.dependencies.is_none());
            assert!(panel.ferron.query.is_none());
            panel.dependencies_active(true, cx);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.ferron.page, 1);
            assert_eq!(
                panel
                    .ferron
                    .dependencies
                    .as_deref()
                    .unwrap_or_default()
                    .len(),
                3
            );
            panel.toggle_dependencies(cx);
            panel.dependencies_active(false, cx);
            panel.dependencies_active(true, cx);
            assert!(panel.ferron.dependencies.is_none());
        });
    }

    #[test]
    fn class_names_and_packages() {
        let template = Template::Java;
        for invalid in ["", "class", "9name", "../Foo", "a/b", "A.java.java", "A.kt"] {
            assert!(template.filename(invalid).is_none());
        }
        assert_eq!(template.filename("Model").as_deref(), Some("Model.java"));
        assert_eq!(
            template.filename("Model.java").as_deref(),
            Some("Model.java")
        );
        let directory = rel_path("module/src/test/java/org/example");
        assert_eq!(
            template.content(directory, rel_path("Model.java")),
            b"package org.example;\n\npublic class Model {\n}\n"
        );
        assert_eq!(
            Template::Kotlin.content(directory, rel_path("Model.kt")),
            b"package org.example\n\nclass Model {\n}\n"
        );
        assert_eq!(
            Template::Python.content(directory, rel_path("Model.py")),
            b"class Model:\n    pass\n"
        );
    }

    #[test]
    fn compact_paths_keep_versions_and_dependency_order() {
        assert_eq!(
            dependency_label("pricing v1 (/tmp/pricing) → math v2 (/tmp/math)"),
            "pricing v1 → math v2"
        );
        assert_eq!(
            dependency_label("org.example:demo:1.0 (*)"),
            "org.example:demo:1.0 (*)"
        );
    }

    #[test]
    fn declared_dependencies() -> Result<()> {
        for (file, text, name) in [
            ("Cargo.toml", "[dependencies]\nserde = '1'", "serde"),
            (
                "package.json",
                r#"{"devDependencies":{"typescript":"5"}}"#,
                "typescript",
            ),
            (
                "pyproject.toml",
                "[project]\ndependencies=['httpx>=0.26']",
                "httpx",
            ),
            (
                "requirements.txt",
                "# comment\n-r other.txt\nrequests[extra]==2\nrequests",
                "requests",
            ),
            (
                "go.mod",
                "require (\n example.com/lib v1.0.0\n)",
                "example.com/lib",
            ),
            (
                "pom.xml",
                "<dependency><groupId>com</groupId><artifactId>demo</artifactId></dependency>",
                "com:demo",
            ),
            ("build.gradle", "implementation 'org:lib:1'", "org:lib"),
            ("build.gradle.kts", "api(\"org:lib:1\")", "org:lib"),
        ] {
            assert_eq!(dependencies(file, text)?, [name]);
        }
        assert!(dependencies("package.json", "{").is_err());
        Ok(())
    }
}
