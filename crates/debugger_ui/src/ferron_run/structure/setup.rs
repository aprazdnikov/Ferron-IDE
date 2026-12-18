use super::*;
use anyhow::{Context as _, Result, ensure};
use db::sqlez::connection::Connection;
use project::trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent};
use sdk::Kind;
use std::{collections::BTreeMap, path::Path};
use ui::Checkbox;
use workspace::{Toast, notifications::NotificationId};

gpui::actions!(ferron, [SetupProject]);

fn key(root: &Path) -> Result<String> {
    Ok(format!(
        "ferron.setup.v1:{}",
        root.to_str().context("Invalid project path")?
    ))
}

pub(super) fn watch(
    workspace: &mut Workspace,
    tracker: Entity<sync::Tracker>,
    cx: &mut Context<Workspace>,
) {
    workspace.register_action({
        let tracker = tracker.clone();
        move |workspace, _: &SetupProject, window, cx| {
            open(workspace, tracker.clone(), Page::Setup, None, window, cx)
        }
    });
    let shown = std::rc::Rc::new(std::cell::Cell::new(false));
    let check = move |workspace: &mut Workspace, cx: &mut Context<Workspace>| {
        if shown.get() || !sdk::trusted(workspace.project().read(cx), cx) {
            return;
        }
        let ready = workspace.project().read(cx).wait_for_initial_scan(cx);
        let shown = shown.clone();
        let tracker = tracker.clone();
        cx.spawn(async move |owner, cx| {
            ready.await;
            let trees = owner.read_with(cx, |workspace, cx| {
                workspace
                    .visible_worktrees(cx)
                    .filter(|tree| {
                        tree.read(cx)
                            .root_entry()
                            .is_some_and(|entry| entry.is_dir())
                    })
                    .map(|tree| (tree.read(cx).abs_path(), tree.read(cx).snapshot(), tree))
                    .collect::<Vec<_>>()
            })?;
            let store = cx.update(|cx| KeyValueStore::global(cx));
            let found = cx
                .background_spawn(async move {
                    let mut found = None;
                    for (root, snapshot, tree) in trees {
                        let cache_key = detection::cache_key(&root);
                        let previous = store
                            .read_kvp(&cache_key)?
                            .and_then(|json| serde_json::from_str(&json).log_err());
                        let initial = previous.is_none();
                        let (cache, changes) = detection::scan_markers(
                            &root,
                            snapshot
                                .files(false, 0)
                                .filter(|entry| !entry.is_external)
                                .map(|entry| entry.path.clone()),
                            previous.unwrap_or_default(),
                        );
                        if initial && !cache.is_empty() {
                            let json = serde_json::to_string(&cache)?;
                            // A user may already have opened a newer preview while startup was scanning.
                            store
                                .write(move |connection| {
                                    connection.exec_bound::<(&str, &str)>(
                                        "INSERT OR IGNORE INTO kv_store(key,value) VALUES (?,?)",
                                    )?((&cache_key, &json))?;
                                    anyhow::Ok(())
                                })
                                .await?;
                        }
                        if !changes.is_empty() {
                            found = Some((tree, true));
                        } else if found.is_none()
                            && !cache.is_empty()
                            && store.read_kvp(&key(&root)?)?.is_none()
                        {
                            found = Some((tree, false));
                        }
                    }
                    anyhow::Ok(found)
                })
                .await?;
            let Some((tree, changed)) = found else {
                return Ok(());
            };
            owner.update(cx, |workspace, cx| {
                if shown.get()
                    || !sdk::trusted(workspace.project().read(cx), cx)
                    || !workspace
                        .visible_worktrees(cx)
                        .any(|current| current == tree)
                {
                    return;
                }
                shown.set(true);
                let owner = workspace.weak_handle();
                let toast = Toast::new(
                    NotificationId::unique::<SetupProject>(),
                    UiLanguage::label(cx, "Project files detected"),
                )
                .on_click(
                    UiLanguage::label(
                        cx,
                        if changed {
                            "Project detection"
                        } else {
                            "Set up project"
                        },
                    ),
                    move |window, cx| {
                        owner
                            .update(cx, |workspace, cx| {
                                if workspace
                                    .visible_worktrees(cx)
                                    .any(|current| current == tree)
                                {
                                    open(
                                        workspace,
                                        tracker.clone(),
                                        if changed {
                                            Page::Detection
                                        } else {
                                            Page::Setup
                                        },
                                        Some(tree.clone()),
                                        window,
                                        cx,
                                    );
                                }
                            })
                            .log_err();
                    },
                )
                .autohide();
                workspace.show_toast(toast, cx);
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    };
    cx.subscribe(workspace.project(), {
        let check = check.clone();
        move |workspace, _, event, cx| {
            if matches!(event, project::Event::WorktreeAdded(_)) {
                check(workspace, cx)
            }
        }
    })
    .detach();
    if let Some(trust) = TrustedWorktrees::try_get_global(cx) {
        let check = check.clone();
        cx.subscribe(&trust, move |workspace, _, event, cx| {
            if let TrustedWorktreesEvent::Trusted(store, _) = event
                && *store == workspace.project().read(cx).worktree_store().downgrade()
            {
                check(workspace, cx);
            }
        })
        .detach();
    }
    check(workspace, cx);
}

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
enum Change {
    Folder(String, Role),
    Sdk(Kind, PathBuf),
}

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct Item {
    module: String,
    change: Change,
}

#[derive(Default)]
pub(super) struct State {
    items: Vec<(Item, bool)>,
    pub(super) applied: bool,
    generation: u64,
    skipped: Vec<String>,
}

fn has_choice(store: &KeyValueStore, root: &Path, module: &Path, kind: Kind) -> Result<bool> {
    for folder in module.ancestors().take_while(|path| path.starts_with(root)) {
        if store.read_kvp(&kind.key(folder)?)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn prepare(
    root: &Path,
    profiles: &BTreeMap<Arc<RelPath>, detection::Profile>,
    entries: &[(Page, Arc<RelPath>)],
    roles: &Roles,
    store: &KeyValueStore,
    generation: u64,
) -> Result<State> {
    if let Some(json) = store.read_kvp(&key(root)?)? {
        let saved: Vec<Item> = serde_json::from_str(&json)?;
        return Ok(State {
            items: saved.into_iter().map(|item| (item, true)).collect(),
            applied: true,
            generation,
            ..Default::default()
        });
    }
    let mut state = State {
        generation,
        ..Default::default()
    };
    let mut candidates = Vec::new();
    for (directory, profile) in profiles {
        let name = directory.as_unix_str();
        let folder = root.join(directory.as_std_path());
        let push = |state: &mut State, change, selected| {
            state.items.push((
                Item {
                    module: name.into(),
                    change,
                },
                selected,
            ))
        };
        for (page, path) in entries {
            if *page != Page::Folders || profiles.contains_key(path) {
                continue;
            }
            let Ok(relative) = path.strip_prefix(directory) else {
                continue;
            };
            let relative = relative.as_unix_str();
            if relative.contains('/')
                && !matches!(
                    relative,
                    "src/main" | "src/test" | "src/main/resources" | "src/test/resources"
                )
            {
                continue;
            }
            let role = suggested(relative);
            if role != Role::Ordinary && !roles.contains_key(path.as_unix_str()) {
                push(
                    &mut state,
                    Change::Folder(path.as_unix_str().into(), role),
                    true,
                );
            }
        }
        if !profile.invalid.is_empty() || !profile.conflicts().is_empty() {
            state.skipped.push(name.into());
            continue;
        }
        for (kind, markers) in [
            (Kind::Rust, &["Rust", "Cargo"][..]),
            (Kind::Node, &["Node.js", "TypeScript", "JavaScript"]),
            (Kind::Go, &["Go"]),
            (Kind::Java, &["JDK", "Maven", "Gradle", "Kotlin", "Java"]),
        ] {
            if !markers.iter().any(|marker| {
                profile.languages.contains_key(*marker) || profile.tools.contains_key(*marker)
            }) || has_choice(store, root, &folder, kind)?
            {
                continue;
            }
            if !candidates.iter().any(|(known, _)| *known == kind) {
                let found = sdk::discover(root, kind)
                    .into_iter()
                    .filter(|path| !path.starts_with(root))
                    .filter_map(|path| sdk::normalize(kind, path).ok())
                    .collect::<Vec<_>>();
                candidates.push((kind, found));
            }
            if let Some((_, paths)) = candidates.iter().find(|(known, _)| *known == kind)
                && let Some(path) = profile.preferred_sdk(kind, paths)
            {
                push(&mut state, Change::Sdk(kind, path.clone()), false);
            }
        }
    }
    Ok(state)
}

fn commit(
    connection: &Connection,
    root: &Path,
    items: &[Item],
    undo: bool,
    conflict: &str,
) -> Result<Roles> {
    let journal = key(root)?;
    let roles_key = FolderProfiles::key(root)?;
    connection.with_savepoint("ferron_setup", || {
        let mut read = connection
            .select_row_bound::<&str, String>("SELECT value FROM kv_store WHERE key = (?)")?;
        let mut write = connection.exec_bound::<(&str, &str)>(
            "INSERT OR REPLACE INTO kv_store(key,value) VALUES ((?),(?))",
        )?;
        let mut remove = connection.exec_bound::<&str>("DELETE FROM kv_store WHERE key = (?)")?;
        let saved = read(&journal)?;
        let json = serde_json::to_string(items)?;
        ensure!(
            !items.is_empty()
                && if undo {
                    saved.as_deref() == Some(json.as_str())
                } else {
                    saved.is_none()
                },
            "{conflict}"
        );
        // Check inherited choices before writing any parent and child SDKs in this plan.
        if !undo {
            for item in items {
                if let Change::Sdk(kind, _) = item.change {
                    let directory = root.join(RelPath::from_unix_str(&item.module)?.as_std_path());
                    for folder in directory
                        .ancestors()
                        .skip(1)
                        .take_while(|path| path.starts_with(root))
                    {
                        ensure!(read(&kind.key(folder)?)?.is_none(), "{conflict}");
                    }
                }
            }
        }
        let mut roles: Roles = read(&roles_key)?
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .unwrap_or_default();
        let mut changed = false;
        for item in items {
            let directory = root.join(RelPath::from_unix_str(&item.module)?.as_std_path());
            match &item.change {
                Change::Folder(path, role) => {
                    if undo {
                        ensure!(roles.remove(path) == Some(*role), "{conflict}");
                    } else {
                        ensure!(roles.insert(path.clone(), *role).is_none(), "{conflict}");
                    }
                    changed = true;
                }
                Change::Sdk(kind, path) => {
                    let name = kind.key(&directory)?;
                    let value = path.to_str().context("Invalid SDK path")?;
                    if undo {
                        // Older root setup journals used root.join("") including the final separator.
                        let name = if item.module.is_empty() && read(&name)?.is_none() {
                            format!("{name}{}", std::path::MAIN_SEPARATOR)
                        } else {
                            name
                        };
                        ensure!(read(&name)?.as_deref() == Some(value), "{conflict}");
                        remove(&name)?;
                    } else {
                        ensure!(read(&name)?.is_none() && path.is_file(), "{conflict}");
                        write((&name, value))?;
                    }
                }
            }
        }
        if changed {
            if roles.is_empty() {
                remove(&roles_key)?;
            } else {
                write((&roles_key, &serde_json::to_string(&roles)?))?;
            }
        }
        if undo {
            remove(&journal)?;
        } else {
            write((&journal, &json))?;
        }
        Ok(roles)
    })
}

impl Structure {
    fn save_setup(&mut self, cx: &mut Context<Self>) {
        let id = self.tree.read(cx).id();
        let undo = self.setup.applied;
        if self.busy
            || !sdk::trusted(self.project.read(cx), cx)
            || self.project.read(cx).worktree_for_id(id, cx).as_ref() != Some(&self.tree)
            || self.tree.read(cx).abs_path().as_ref() != self.root.as_path()
            || (!undo && self.tracker.read(cx).generation(id) != self.setup.generation)
        {
            self.error = UiLanguage::label(cx, "Project changed. Refresh the preview.").into();
            cx.notify();
            return;
        }
        let items: Vec<_> = self
            .setup
            .items
            .iter()
            .filter(|(_, selected)| *selected)
            .map(|(item, _)| item.clone())
            .collect();
        if items.is_empty() {
            return;
        }
        let store = KeyValueStore::global(cx);
        let root = self.root.clone();
        let conflict = UiLanguage::label(cx, "Settings changed. No changes were made.");
        let snapshot = sdk::restart::Snapshot::capture(
            self.project.read(cx),
            id,
            |kind, path| {
                items.iter().any(|item| {
                    matches!(item.change,Change::Sdk(candidate,_) if candidate==kind)
                        && RelPath::from_unix_str(&item.module)
                            .is_ok_and(|dir| path.starts_with(dir))
                })
            },
            cx,
        );
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let changes = items.clone();
            let result = store
                .write(move |connection| commit(connection, &root, &changes, undo, &conflict))
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(roles) => {
                        this.roles = roles.clone();
                        this.original = roles;
                        cx.set_global(FolderProfiles::default());
                        sdk::changed(cx);
                        snapshot.apply(&this.project, cx);
                        this.select(this.tree.clone(), cx);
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

    pub(super) fn setup_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let language = UiLanguage::current(cx);
        let applied = self.setup.applied;
        let selected = self
            .setup
            .items
            .iter()
            .filter(|(_, checked)| *checked)
            .count();
        let mut list = v_flex()
            .id("setup-items")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1();
        list = list.children(sdk::restart::buttons(&self.workspace, &self.root, None, cx));
        for change in &self.detection_changes {
            list = list.child(
                Label::new(change.clone())
                    .color(Color::Accent)
                    .size(LabelSize::Small),
            );
        }
        let mut last = None;
        let title = |name: &str| {
            if name.is_empty() {
                language.translate("Project root").to_owned()
            } else {
                name.to_owned()
            }
        };
        for (index, (item, checked)) in self.setup.items.iter().enumerate() {
            if last != Some(&item.module) {
                last = Some(&item.module);
                list = list.child(
                    div()
                        .pt_2()
                        .child(Label::new(title(&item.module)).weight(FontWeight::SEMIBOLD)),
                );
            }
            let label = match &item.change {
                Change::Folder(path, role) => {
                    format!("{}  ·  {path}", language.translate(role.title()))
                }
                Change::Sdk(kind, path) => format!("{}  ·  {}", kind.title(), path.display()),
            };
            list = list.child(
                div().pl_3().child(
                    Checkbox::new(("project-setting", index), (*checked).into())
                        .label(label)
                        .disabled(applied || self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.setup.applied
                                && !this.busy
                                && let Some((_, checked)) = this.setup.items.get_mut(index)
                            {
                                *checked = !*checked;
                                cx.notify();
                            }
                        })),
                ),
            );
        }
        for module in &self.setup.skipped {
            list = list.child(
                Label::new(format!(
                    "{} · {}",
                    title(module),
                    language.translate("Resolve conflicts before selecting an SDK")
                ))
                .color(Color::Warning),
            );
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                Label::new(language.translate(if applied {
                    "Project settings applied"
                } else {
                    "Review folder roles and optional SDKs. No packages will be installed."
                }))
                .color(if applied {
                    Color::Success
                } else {
                    Color::Muted
                }),
            )
            .when(!self.busy && self.setup.items.is_empty(), |view| {
                view.child(
                    Label::new(language.translate("No suggested changes")).color(Color::Muted),
                )
            })
            .child(list)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("setup-reload", language.translate("Refresh"))
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.select(this.tree.clone(), cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(
                            "setup-save",
                            format!(
                                "{} ({selected})",
                                language.translate(if applied { "Undo setup" } else { "Apply" })
                            ),
                        )
                        .disabled(self.busy || selected == 0)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, _, cx| this.save_setup(cx))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Result<Connection> {
        let db = Connection::open_memory(None);
        db.exec("CREATE TABLE kv_store(key TEXT PRIMARY KEY, value TEXT NOT NULL)")?()?;
        Ok(db)
    }

    fn sample() -> Result<Vec<Item>> {
        Ok(vec![
            Item {
                module: "app".into(),
                change: Change::Sdk(Kind::Rust, std::env::current_exe()?),
            },
            Item {
                module: "app".into(),
                change: Change::Folder("app/src".into(), Role::Sources),
            },
        ])
    }

    #[test]
    fn inherited_choice_changed_after_preview() -> Result<()> {
        let db = database()?;
        let root = std::env::temp_dir();
        let key = Kind::Rust.key(&root)?;
        db.exec_bound::<&str>("INSERT INTO kv_store VALUES(?, 'manual')")?(&key)?;
        assert!(commit(&db, &root, &sample()?, false, "changed").is_err());
        let mut read =
            db.select_row_bound::<&str, String>("SELECT value FROM kv_store WHERE key=?")?;
        assert_eq!(read(&key)?.as_deref(), Some("manual"));
        assert_eq!(read(&Kind::Rust.key(&root.join("app"))?)?, None);
        Ok(())
    }

    #[test]
    fn concurrent_manual_edit_rolls_back_the_whole_transaction() -> Result<()> {
        let db = database()?;
        let root = std::env::temp_dir();
        let items = sample()?;
        let sdk = Kind::Rust.key(&root.join("app"))?;
        let roles = FolderProfiles::key(&root)?;
        let mut read =
            db.select_row_bound::<&str, String>("SELECT value FROM kv_store WHERE key=(?)")?;
        let mut set =
            db.exec_bound::<(&str, &str)>("INSERT OR REPLACE INTO kv_store VALUES((?),(?))")?;
        set((&roles, r#"{"app/src":"Tests"}"#))?;
        assert!(commit(&db, &root, &items, false, "changed").is_err());
        assert_eq!(read(&sdk)?, None);
        assert_eq!(read(&key(&root)?)?, None);
        set((&roles, r#"{"manual":"Tests"}"#))?;
        commit(&db, &root, &items, false, "changed")?;
        let saved = read(&sdk)?;
        assert!(saved.is_some());
        set((&roles, r#"{"manual":"Tests","app/src":"Resources"}"#))?;
        assert!(commit(&db, &root, &items, true, "changed").is_err());
        assert_eq!(read(&sdk)?, saved);
        assert!(read(&key(&root)?)?.is_some());
        set((
            &roles,
            r#"{"manual":"Tests","app/src":"Sources","docs":"Resources"}"#,
        ))?;
        let remaining = commit(&db, &root, &items, true, "changed")?;
        assert_eq!(
            remaining,
            Roles::from([
                ("manual".into(), Role::Tests),
                ("docs".into(), Role::Resources)
            ])
        );
        assert_eq!(read(&sdk)?, None);
        assert_eq!(read(&key(&root)?)?, None);
        Ok(())
    }

    #[test]
    fn undo_does_not_replace_a_new_sdk_or_a_different_preview() -> Result<()> {
        let db = database()?;
        let root = std::env::temp_dir();
        let items = sample()?;
        commit(&db, &root, &items, false, "changed")?;
        assert!(commit(&db, &root, &items, false, "changed").is_err());
        let mut changed = items.clone();
        changed.reverse();
        assert!(commit(&db, &root, &changed, true, "changed").is_err());
        let sdk = Kind::Rust.key(&root.join("app"))?;
        db.exec_bound::<&str>("UPDATE kv_store SET value='manual' WHERE key=(?)")?(&sdk)?;
        assert!(commit(&db, &root, &items, true, "changed").is_err());
        assert_eq!(
            db.select_row_bound::<&str, String>("SELECT value FROM kv_store WHERE key=(?)")?(&sdk)?
                .as_deref(),
            Some("manual")
        );
        Ok(())
    }
}
