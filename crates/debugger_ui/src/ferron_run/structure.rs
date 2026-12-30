mod detection;
mod graph;
mod setup;
mod sync;
use super::{active_tree, modules, packages, sdk};
use db::kvp::KeyValueStore;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, WeakEntity};
use project::{ProjectPath, Worktree};
use settings::UiLanguage;
use std::{path::PathBuf, sync::Arc};
use ui::{ContextMenu, DropdownMenu, prelude::*};
use ui_input::InputField;
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    DismissDecision, ModalView, Workspace,
    ferron::{FolderProfiles, FolderRole as Role, ProjectStructure, Roles},
    notifications::NotifyTaskExt,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Modules,
    Detection,
    Setup,
    Graph,
    Sync,
    Folders,
    Sdks,
    Libraries,
    Dependencies,
}

fn suggested(path: &str) -> Role {
    match path.rsplit('/').next() {
        Some("test" | "tests" | "__tests__") => Role::Tests,
        Some("resources") => Role::Resources,
        Some("src" | "srcs" | "main") => Role::Sources,
        Some("libs" | "lib") => Role::Libraries,
        Some(
            "target" | "node_modules" | ".venv" | ".gradle" | "build" | "dist" | "__pycache__"
            | ".git",
        ) => Role::Excluded,
        _ if path.contains("/test/") => Role::Tests,
        _ if path.contains("/main/") => Role::Sources,
        _ => Role::Ordinary,
    }
}

fn file_page(path: &str) -> Option<Page> {
    match path.rsplit('/').next()? {
        "Cargo.toml"
        | "go.mod"
        | "package.json"
        | "requirements.txt"
        | "pyproject.toml"
        | "settings.gradle"
        | "settings.gradle.kts"
        | "pom.xml"
        | "build.gradle"
        | "build.gradle.kts" => Some(Page::Dependencies),
        _ if matches!(
            path.rsplit_once('.')?.1,
            "jar" | "aar" | "so" | "dll" | "dylib" | "a" | "klib" | "whl" | "rlib"
        ) =>
        {
            Some(Page::Libraries)
        }
        _ => None,
    }
}

struct Structure {
    focus: FocusHandle,
    tracker: Entity<sync::Tracker>,
    issues: Vec<modules::Issue>,
    node: Option<super::build::System>,
    workspace: WeakEntity<Workspace>,
    project: Entity<project::Project>,
    preview: Option<modules::Change>,
    nested: Vec<modules::Module>,
    setup: setup::State,
    detection_changes: Vec<String>,
    preview_generation: Option<u64>,
    profiles: std::collections::BTreeMap<Arc<RelPath>, detection::Profile>,
    directory: Arc<RelPath>,
    modules: Vec<Entity<Worktree>>,
    tree: Entity<Worktree>,
    root: PathBuf,
    page: Page,
    original: Roles,
    roles: Roles,
    entries: Vec<(Page, Arc<RelPath>)>,
    rows: Vec<Arc<RelPath>>,
    filter: Entity<InputField>,
    python: Option<String>,
    busy: bool,
    error: String,
}

pub(super) fn init(cx: &mut App) {
    cx.set_global(FolderProfiles::default());
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        let tracker = sync::watch(workspace, cx);
        setup::watch(workspace, tracker.clone(), cx);
        workspace.register_action({
            let tracker = tracker.clone();
            move |workspace, _: &ProjectStructure, window, cx| {
                open(workspace, tracker.clone(), Page::Modules, None, window, cx)
            }
        });
        workspace.register_action(
            move |workspace, _: &workspace::ferron::ReloadProject, window, cx| {
                open(workspace, tracker.clone(), Page::Sync, None, window, cx)
            },
        );
    })
    .detach();
}

fn open(
    workspace: &mut Workspace,
    tracker: Entity<sync::Tracker>,
    page: Page,
    target: Option<Entity<Worktree>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if page == Page::Sync
        && let Some(view) = workspace.active_modal::<Structure>(cx)
    {
        view.update(cx, |view, cx| {
            if !view.busy && view.preview.is_none() && view.original == view.roles {
                view.page = Page::Sync;
                view.select(view.tree.clone(), cx);
            }
        });
        return;
    }
    let Some(tree) = target
        .or_else(|| tracker.read(cx).preferred(page, workspace, cx))
        .or_else(|| active_tree(workspace, cx))
        .filter(|_| sdk::trusted(workspace.project().read(cx), cx))
    else {
        workspace.show_error(
            anyhow::anyhow!(UiLanguage::label(cx, "Choose a trusted local folder")),
            cx,
        );
        return;
    };
    let modules = workspace
        .visible_worktrees(cx)
        .filter(|tree| {
            tree.read(cx)
                .root_entry()
                .is_some_and(|entry| entry.is_dir())
        })
        .collect();
    let owner = workspace.weak_handle();
    let project = workspace.project().clone();
    workspace.toggle_modal(window, cx, move |window, cx| {
        let filter = cx.new(|cx| {
            let placeholder = UiLanguage::current(cx).translate("Search");
            InputField::new(window, cx, placeholder).tab_stop(true)
        });
        cx.observe(&filter, |this: &mut Structure, _, cx| this.refresh(cx))
            .detach();
        cx.observe(&tracker, |this: &mut Structure, _, cx| {
            this.sync_updated(cx)
        })
        .detach();
        let mut view = Structure {
            tracker,
            issues: Vec::new(),
            node: None,
            focus: cx.focus_handle(),
            workspace: owner,
            project,
            preview: None,
            nested: vec![],
            setup: Default::default(),
            detection_changes: Vec::new(),
            preview_generation: None,
            profiles: Default::default(),
            directory: RelPath::empty_arc(),
            modules,
            tree: tree.clone(),
            root: Default::default(),
            page,
            original: Default::default(),
            roles: Default::default(),
            entries: vec![],
            rows: vec![],
            filter,
            python: None,
            busy: false,
            error: String::new(),
        };
        view.select(tree, cx);
        view
    });
}

impl Structure {
    fn select(&mut self, tree: Entity<Worktree>, cx: &mut Context<Self>) {
        if self.busy || self.roles != self.original {
            return;
        }
        if self.tree != tree || self.root != tree.read(cx).abs_path().as_ref() {
            self.preview_generation = None;
        }
        self.root = tree.read(cx).abs_path().to_path_buf();
        self.tree = tree.clone();
        self.nested.clear();
        self.profiles.clear();

        self.setup = Default::default();
        self.directory = RelPath::empty_arc();
        self.error.clear();
        self.entries.clear();
        self.rows.clear();
        self.python = None;
        self.original.clear();
        self.roles.clear();
        match FolderProfiles::read(&self.root, cx) {
            Ok(roles) => {
                self.original = roles.clone();
                self.roles = roles;
            }
            Err(error) => {
                self.error = error.to_string();
                cx.notify();
                return;
            }
        }
        let generation = self.tracker.read(cx).generation(tree.read(cx).id());
        if self.preview_generation != Some(generation) {
            self.detection_changes.clear();
        }
        let snapshot = tree.read(cx).snapshot();
        let root = self.root.clone();
        self.busy = true;
        let setup =
            (self.page == Page::Setup).then(|| (self.roles.clone(), KeyValueStore::global(cx)));
        let cache_store = KeyValueStore::global(cx);
        let scan = cx.background_spawn(async move {
            let entries: Vec<_> = snapshot
                .entries(false, 0)
                .filter(|entry| !entry.path.is_empty() && !entry.is_external)
                .filter_map(|entry| {
                    let page = if entry.is_dir() {
                        Page::Folders
                    } else {
                        file_page(entry.path.as_unix_str())?
                    };
                    Some((page, entry.path.clone()))
                })
                .collect();
            let node = if entries
                .iter()
                .any(|(_, path)| path.as_unix_str() == "package.json")
            {
                super::build::System::node(&root).ok()
            } else {
                None
            };
            let key = detection::cache_key(&root);
            let mut previous: detection::Cache = cache_store
                .read_kvp(&key)
                .log_err()
                .flatten()
                .and_then(|json| serde_json::from_str(&json).log_err())
                .unwrap_or_default();
            let (nested, errors) = modules::discover_cached(
                &root,
                entries
                    .iter()
                    .filter(|(page, _)| *page == Page::Dependencies)
                    .map(|(_, path)| path.clone()),
                &mut previous.manifests,
            );
            let (profiles, cache, changes) = detection::incremental(
                &root,
                || {
                    snapshot
                        .entries(false, 0)
                        .filter(|entry| !entry.is_dir() && !entry.is_external)
                        .map(|entry| entry.path.clone())
                },
                previous,
            );
            let checkpoint = serde_json::to_string(&cache)
                .log_err()
                .map(|json| (cache_store, key, json));
            let plan = setup
                .map(|(roles, store)| {
                    setup::prepare(&root, &profiles, &entries, &roles, &store, generation)
                })
                .transpose();
            (
                entries, nested, errors, node, profiles, plan, changes, checkpoint,
            )
        });
        cx.spawn(async move |this, cx| {
            let (entries, nested, errors, node, profiles, plan, changes, checkpoint) = scan.await;
            this.update(cx, |this, cx| {
                if this.tracker.read(cx).generation(tree.read(cx).id()) != generation {
                    this.busy = false;
                    this.select(tree, cx);
                    return;
                }
                // A background visit to another tab must not consume the branch preview.
                if (changes.is_empty() || matches!(this.page, Page::Detection | Page::Setup))
                    && let Some((store, key, json)) = checkpoint
                {
                    cx.background_spawn(async move {
                        store.write_kvp(key, json).await.log_err();
                    })
                    .detach();
                }
                this.profiles = profiles;
                if !changes.is_empty() || this.preview_generation != Some(generation) {
                    this.detection_changes = changes;
                    this.preview_generation = Some(generation);
                }
                this.node = node;
                this.entries = entries;
                this.nested = nested;
                this.error = errors
                    .first()
                    .map(|issue| issue.message.clone())
                    .unwrap_or_default();
                this.issues = errors;
                match plan {
                    Ok(Some(plan)) => this.setup = plan,
                    Ok(None) => {}
                    Err(error) => this.error = error.to_string(),
                }
                this.tracker.update(cx, |tracker, cx| {
                    tracker.acknowledge(tree.read(cx).id(), generation)
                });
                this.busy = false;
                this.choose(RelPath::empty_arc(), cx)
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    fn location(&self, cx: &App) -> ProjectPath {
        ProjectPath {
            worktree_id: self.tree.read(cx).id(),
            path: self.directory.clone(),
        }
    }
    fn choose(&mut self, directory: Arc<RelPath>, cx: &mut Context<Self>) {
        if self.busy || self.roles != self.original {
            return;
        }
        self.directory = directory;
        self.python = None;
        if self.page != Page::Sdks {
            self.refresh(cx);
            return;
        }
        let location = self.location(cx);
        let python = self
            .project
            .read(cx)
            .active_toolchain(location.clone(), "Python".into(), cx);
        cx.spawn(async move |this, cx| {
            let path = python.await.map(|tool| tool.path.to_string());
            this.update(cx, |this, cx| {
                if this.location(cx) == location {
                    this.python = path;
                    cx.notify()
                }
            })
            .log_err();
        })
        .detach();
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.read(cx).text(cx).to_lowercase();
        self.rows = self
            .entries
            .iter()
            .filter(|(page, path)| {
                if !path.starts_with(&self.directory) || path == &self.directory {
                    return false;
                }
                let name = path.as_unix_str();
                (*page == self.page
                    || (self.page == Page::Libraries
                        && *page == Page::Folders
                        && self
                            .roles
                            .get(name)
                            .copied()
                            .unwrap_or_else(|| suggested(name))
                            == Role::Libraries))
                    && (filter.is_empty() || name.to_lowercase().contains(&filter))
            })
            .map(|(_, path)| path.clone())
            .collect();
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.original == self.roles {
            return;
        }
        let store = KeyValueStore::global(cx);
        let root = self.root.clone();
        let roles = self.roles.clone();
        let original = self.original.clone();
        let conflict = UiLanguage::label(cx, "Folder roles changed. Reopen Project Structure.");
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result: anyhow::Result<()> = async {
                let key = FolderProfiles::key(&root)?;
                let current: Roles = store
                    .read_kvp(&key)?
                    .map(|json| serde_json::from_str(&json))
                    .transpose()?
                    .unwrap_or_default();
                anyhow::ensure!(current == original, "{conflict}");
                store.write_kvp(key, serde_json::to_string(&roles)?).await?;
                Ok(())
            }
            .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.original = roles;
                        this.error.clear();
                        cx.set_global(FolderProfiles::default());
                    }
                    Err(error) => this.error = error.to_string(),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    fn launch(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Workspace, Entity<Worktree>, &mut Window, &mut Context<Workspace>)
        + 'static,
    ) {
        if self.busy || self.original != self.roles {
            return;
        }
        let owner = self.workspace.clone();
        let tree = self.tree.clone();
        let directory = self.directory.clone();
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| {
            owner
                .update(cx, |workspace, cx| {
                    if (!directory.is_empty()
                        && !tree
                            .read(cx)
                            .entry_for_path(&directory)
                            .is_some_and(|entry| entry.is_dir() && !entry.is_external))
                        || !sdk::trusted(workspace.project().read(cx), cx)
                        || !workspace
                            .visible_worktrees(cx)
                            .any(|current| current == tree)
                    {
                        workspace.show_error(
                            anyhow::anyhow!(UiLanguage::label(cx, "Choose a trusted local folder")),
                            cx,
                        );
                        return;
                    }
                    action(workspace, tree, window, cx);
                })
                .log_err();
        });
    }
}
impl EventEmitter<DismissEvent> for Structure {}
impl Focusable for Structure {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl ModalView for Structure {
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        DismissDecision::Dismiss(!self.busy && self.original == self.roles)
    }
}

impl Render for Structure {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let size = window.viewport_size();
        let dirty = self.roles != self.original;
        let locked = dirty || self.busy;
        let colors = cx.theme().colors().clone();
        let mut sidebar = v_flex()
            .id("structure-navigation")
            .overflow_y_scroll()
            .w(px(208.))
            .flex_none()
            .bg(colors.panel_background)
            .border_r_1()
            .border_color(colors.border_variant)
            .p_2()
            .gap_0p5();
        let mut heading = "";
        for (page, title, icon) in [
            (Page::Modules, "Modules", IconName::Box),
            (Page::Folders, "Folder roles", IconName::Folder),
            (Page::Sdks, "SDKs", IconName::Code),
            (Page::Libraries, "Local libraries", IconName::Book),
            (Page::Dependencies, "Dependencies", IconName::ListTree),
            (Page::Graph, "Module graph", IconName::GitGraph),
            (Page::Sync, "Project sync", IconName::RotateCw),
            (
                Page::Detection,
                "Project detection",
                IconName::MagnifyingGlass,
            ),
            (Page::Setup, "Set up project", IconName::Settings),
        ] {
            let active = self.page == page;
            if active {
                heading = language.translate(title);
            }
            let disabled = self.preview.is_some()
                || self.busy
                || (matches!(
                    page,
                    Page::Graph | Page::Sync | Page::Detection | Page::Setup
                ) && dirty);
            let hover = colors.ghost_element_hover;
            sidebar = sidebar.child(
                h_flex()
                    .id(title)
                    .w_full()
                    .h(px(30.))
                    .rounded_md()
                    .px_2()
                    .gap_2()
                    .when(active, |row| row.bg(colors.element_selected))
                    .when(disabled, |row| row.opacity(0.55))
                    .when(!disabled, |row| {
                        row.cursor_pointer()
                            .when(!active, |row| row.hover(move |style| style.bg(hover)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.page = page;
                                if matches!(page, Page::Setup | Page::Detection) {
                                    this.select(this.tree.clone(), cx);
                                } else if page == Page::Sdks {
                                    this.choose(this.directory.clone(), cx);
                                } else if page == Page::Sync {
                                    this.choose(RelPath::empty_arc(), cx);
                                }
                                this.filter.update(cx, |field, cx| field.clear(window, cx));
                                this.refresh(cx);
                            }))
                    })
                    .child(Icon::new(icon).size(IconSize::Small).color(if active {
                        Color::Accent
                    } else {
                        Color::Muted
                    }))
                    .child(Label::new(language.translate(title))),
            );
        }
        let selected_root = self.tree.read(cx).absolutize(&self.directory);
        let mut body = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(colors.editor_background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(Label::new(heading).weight(FontWeight::SEMIBOLD))
                    .child(
                        Label::new(selected_root.display().to_string())
                            .color(Color::Muted)
                            .size(LabelSize::Small)
                            .truncate(),
                    ),
            );
        match self.page {
            Page::Setup => body = body.child(self.setup_page(cx)),
            Page::Detection => body = body.child(self.detection_page(cx)),
            Page::Sync => body = body.child(self.sync_page(cx)),
            Page::Graph => {
                body = body.child(self.graph(cx));
            }
            Page::Modules => {
                let mut modules = v_flex().id("modules").overflow_y_scroll().flex_1().gap_1();
                for (index, tree) in self.modules.iter().enumerate() {
                    let selected = *tree == self.tree;
                    let tree = tree.clone();
                    modules = modules.child(
                        Button::new(
                            ("module", index),
                            tree.read(cx).abs_path().display().to_string(),
                        )
                        .disabled(locked)
                        .toggle_state(tree == self.tree && self.directory.is_empty())
                        .on_click(cx.listener(move |this, _, _, cx| this.select(tree.clone(), cx))),
                    );
                    if selected {
                        for (number, module) in self.nested.iter().enumerate() {
                            let path = module.path.clone();
                            let labels =
                                module.labels.iter().cloned().collect::<Vec<_>>().join(", ");
                            let mut title = format!("{} · {labels}", path.as_unix_str());
                            if !module.links.is_empty() {
                                title.push_str(" → ");
                                title.push_str(
                                    &module.links.iter().cloned().collect::<Vec<_>>().join(", "),
                                );
                            }
                            modules = modules.child(
                                div().pl_4().child(
                                    Button::new(("nested", number), title)
                                        .disabled(locked)
                                        .toggle_state(path == self.directory)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.choose(path.clone(), cx)
                                        })),
                                ),
                            );
                        }
                    }
                }
                body = body
                    .child(Label::new(language.translate(
                        "Select a project folder to configure its SDKs and dependencies.",
                    )))
                    .child(modules)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new(
                                    "add-module",
                                    language.translate("Add Folder to Project…"),
                                )
                                .disabled(locked)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.launch(window, cx, |_, _, window, cx| {
                                            window.dispatch_action(
                                                Box::new(workspace::AddFolderToProject),
                                                cx,
                                            )
                                        })
                                    },
                                )),
                            )
                            .child(
                                Button::new(
                                    "settings",
                                    language.translate("Open Project Settings"),
                                )
                                .disabled(locked)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.launch(window, cx, |_, _, window, cx| {
                                            window.dispatch_action(
                                                Box::new(zed_actions::OpenProjectSettings),
                                                cx,
                                            )
                                        })
                                    },
                                )),
                            ),
                    );
            }
            Page::Sdks => {
                for kind in sdk::KINDS {
                    let path = if kind == sdk::Kind::Python {
                        self.python.clone()
                    } else {
                        match kind.read(&selected_root, cx) {
                            Ok(path) => path.map(|path| path.display().to_string()),
                            Err(error) => Some(error.to_string()),
                        }
                    };
                    body = body.child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new(kind.title(), kind.title())
                                    .style(ButtonStyle::Outlined)
                                    .disabled(locked)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let location = this.location(cx);
                                        this.launch(
                                            window,
                                            cx,
                                            move |workspace, tree, window, cx| {
                                                sdk::open(
                                                    workspace, tree, location, kind, window, cx,
                                                )
                                            },
                                        )
                                    })),
                            )
                            .child(
                                Label::new(path.unwrap_or_else(|| {
                                    language.translate("No SDK selected").into()
                                }))
                                .truncate(),
                            ),
                    );
                }
            }
            _ => {
                if self.page == Page::Dependencies {
                    body = body.child(
                        Button::new("packages", language.translate("Manage root dependencies"))
                            .disabled(locked)
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let location = this.location(cx);
                                this.launch(window, cx, move |workspace, _, window, cx| {
                                    packages::open(workspace, Some(location), window, cx)
                                })
                            })),
                    );
                } else if self.page == Page::Folders {
                    body = body.child(
                        Label::new(language.translate(
                            "Local roles only. Excluded folders are hidden in Packages.",
                        ))
                        .size(LabelSize::Small),
                    );
                }
                body = body.child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(language.translate("Filter paths")))
                        .child(div().flex_1().child(self.filter.clone())),
                );
                if self.rows.is_empty() && !self.busy {
                    body = body.child(
                        Label::new(language.translate("No matching paths")).color(Color::Muted),
                    );
                }
                let list = gpui::uniform_list(
                    "structure-paths",
                    self.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                        this.rows
                            .get(range.clone())
                            .unwrap_or_default()
                            .iter()
                            .enumerate()
                            .map(|(offset, path)| {
                                let index = range.start + offset;
                                let name = path.as_unix_str().to_string();
                                let mut row = h_flex().w_full().h(px(34.)).gap_2().child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Label::new(name.clone()).truncate()),
                                );
                                if this.page == Page::Folders {
                                    let current = this.roles.get(&name).copied();
                                    let label = language.translate(Role::title(
                                        current.unwrap_or_else(|| suggested(&name)),
                                    ));
                                    let label = if current.is_none() {
                                        format!("{} · {label}", language.translate("Automatic"))
                                    } else {
                                        label.into()
                                    };
                                    let owner = cx.weak_entity();
                                    let menu =
                                        ContextMenu::build(window, cx, move |mut menu, _, _| {
                                            for role in [
                                                None,
                                                Some(Role::Sources),
                                                Some(Role::Tests),
                                                Some(Role::Resources),
                                                Some(Role::Libraries),
                                                Some(Role::Excluded),
                                                Some(Role::Ordinary),
                                            ] {
                                                let owner = owner.clone();
                                                let name = name.clone();
                                                menu = menu.entry(
                                                    language.translate(
                                                        role.map(Role::title)
                                                            .unwrap_or("Automatic"),
                                                    ),
                                                    None,
                                                    move |_, cx| {
                                                        owner
                                                            .update(cx, |this, cx| {
                                                                if this.busy {
                                                                    return;
                                                                }
                                                                if let Some(role) = role {
                                                                    this.roles
                                                                        .insert(name.clone(), role);
                                                                } else {
                                                                    this.roles.remove(&name);
                                                                }
                                                                cx.notify();
                                                            })
                                                            .log_err();
                                                    },
                                                );
                                            }
                                            menu
                                        });
                                    row =
                                        row.child(DropdownMenu::new(("role", index), label, menu));
                                } else if this
                                    .tree
                                    .read(cx)
                                    .entry_for_path(path)
                                    .is_some_and(|entry| entry.is_dir())
                                {
                                    row = row.child(
                                        Label::new(language.translate("Library folder"))
                                            .color(Color::Muted),
                                    );
                                } else if this.page == Page::Dependencies {
                                    let path = path.clone();
                                    row = row.child(
                                        Button::new(("open", index), language.translate("Open"))
                                            .disabled(locked)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let path = path.clone();
                                                this.launch(
                                                    window,
                                                    cx,
                                                    move |workspace, tree, window, cx| {
                                                        workspace
                                                            .open_path(
                                                                ProjectPath {
                                                                    worktree_id: tree.read(cx).id(),
                                                                    path,
                                                                },
                                                                None,
                                                                true,
                                                                window,
                                                                cx,
                                                            )
                                                            .detach_and_notify_err(
                                                                workspace.weak_handle(),
                                                                window,
                                                                cx,
                                                            );
                                                    },
                                                );
                                            })),
                                    );
                                }
                                row
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1();
                body = body.child(list);
            }
        }
        v_flex()
            .track_focus(&self.focus)
            .key_context("ProjectStructure")
            .w(size.width.min(px(940.)) * 0.95)
            .h(size.height.min(px(680.)) * 0.9)
            .elevation_3(cx)
            .overflow_hidden()
            .bg(colors.panel_background)
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                if !this.busy && this.preview.take().is_some() {
                    cx.notify();
                } else if !this.busy && this.roles == this.original {
                    cx.emit(DismissEvent)
                }
            }))
            .child(
                h_flex()
                    .h(px(44.))
                    .px_4()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Label::new(language.translate("Project Structure"))
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar.h_full())
                    .child(body),
            )
            .child(
                h_flex()
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .h(px(52.))
                    .px_4()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            Label::new(if self.busy {
                                language.translate("Scanning…").to_string()
                            } else if !self.error.is_empty()
                                && (self.page != Page::Sync || self.issues.is_empty())
                            {
                                self.error.clone()
                            } else if dirty {
                                language.translate("Apply or discard folder changes").into()
                            } else {
                                String::new()
                            })
                            .truncate(),
                        ),
                    )
                    .when(dirty || self.preview.is_some(), |row| {
                        row.child(
                            Button::new("apply", language.translate("Apply"))
                                .disabled((!dirty && self.preview.is_none()) || self.busy)
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(change) = &this.preview {
                                        this.change_link(change.target.clone(), cx)
                                    } else {
                                        this.apply(cx)
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new(
                            "close",
                            language.translate(
                                if self.preview.is_some()
                                    || (self.page == Page::Setup && !self.setup.applied)
                                {
                                    "Cancel"
                                } else if dirty {
                                    "Discard changes"
                                } else {
                                    "Close"
                                },
                            ),
                        )
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Large)
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.preview.take().is_some() {
                                this.error.clear();
                                cx.notify();
                                return;
                            }
                            this.roles = this.original.clone();
                            cx.emit(DismissEvent)
                        })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_paths() {
        assert!(file_page("backend/pom.xml") == Some(Page::Dependencies));
        assert!(file_page("lib/util.jar") == Some(Page::Libraries));
        assert!(file_page("lib/util.jar.txt").is_none());
        assert_eq!(suggested("app/src/test/kotlin"), Role::Tests);
        assert_eq!(suggested("app/src/main/resources"), Role::Resources);
        assert_eq!(suggested("src2"), Role::Ordinary);
    }
}
