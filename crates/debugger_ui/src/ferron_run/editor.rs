use super::{Controls, Key, active_tree, templates};
use anyhow::{Context as _, Result, ensure};
use dap::{DapRegistry, adapters::DebugAdapterName};
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, WeakEntity};
use project::{Project, ProjectPath};
use serde_json::{Value, json};
use std::path::PathBuf;
use task::{DebugScenario, TaskTemplate};
use ui::{ContextMenu, DropdownMenu, ListItem, TintColor, prelude::*};
use ui_input::InputField;
use util::{ResultExt as _, shell::ShellKind};
use workspace::{DismissDecision, ModalView, notifications::NotifyTaskExt};

struct Document {
    text: String,
    items: Vec<Value>,
}

impl Document {
    fn parse(text: String) -> Result<Self> {
        let items: Vec<Value> = settings::parse_json_with_comments(&text)?;
        ensure!(
            items.iter().all(Value::is_object),
            "Expected a list of configuration objects"
        );
        Ok(Self { text, items })
    }

    fn change(&mut self, index: Option<usize>, value: Option<Value>) -> Result<()> {
        let mut text = self.text.clone();
        let mut items = self.items.clone();
        let indent = settings::infer_json_indent_size(&text);
        match (index, value) {
            (Some(index), Some(value)) => {
                let old = items.get_mut(index).context("Missing configuration")?;
                let before = old.as_object().context("Expected an object")?;
                let after = value.as_object().context("Expected an object")?;
                for key in before
                    .keys()
                    .chain(after.keys().filter(|key| !before.contains_key(*key)))
                {
                    if before.get(key) != after.get(key) {
                        let (range, replacement) =
                            settings::replace_top_level_array_value_in_json_text(
                                &text,
                                &[key],
                                after.get(key),
                                None,
                                index,
                                indent,
                            );
                        text.replace_range(range, &replacement);
                    }
                }
                *old = value;
            }
            (Some(index), None) => {
                ensure!(index < items.len(), "Missing configuration");
                let (range, replacement) = settings::replace_top_level_array_value_in_json_text(
                    &text,
                    &[] as &[&str],
                    None,
                    None,
                    index,
                    indent,
                );
                text.replace_range(range, &replacement);
                items.remove(index);
            }
            (None, Some(value)) => {
                let (range, replacement) =
                    settings::append_top_level_array_value_in_json_text(&text, &value, indent);
                text.replace_range(range, &replacement);
                items.push(value);
            }
            (None, None) => return Ok(()),
        }
        let updated = Self::parse(text)?;
        ensure!(
            updated.items == items,
            "Cannot preserve this file's layout. Edit it in JSON."
        );
        *self = updated;
        Ok(())
    }
}

fn words(values: impl Iterator<Item = String>) -> Option<String> {
    values
        .map(|word| {
            ShellKind::Posix
                .try_quote(&word)
                .map(|quoted| quoted.into_owned())
        })
        .collect::<Option<Vec<_>>>()
        .map(|words| words.join(" "))
}

fn display_value(key: &str, value: Option<&Value>) -> Option<String> {
    match (key, value) {
        (_, None) => Some(String::new()),
        ("port", Some(Value::Number(port))) => Some(port.to_string()),
        ("args", Some(Value::Array(args))) if args.iter().all(Value::is_string) => {
            words(args.iter().filter_map(Value::as_str).map(str::to_owned))
        }
        ("env", Some(Value::Object(env))) if env.values().all(Value::is_string) => words(
            env.iter()
                .filter_map(|(name, value)| Some(format!("{name}={}", value.as_str()?))),
        ),
        ("args" | "env", _) => None,
        (_, Some(Value::String(value))) if !value.contains(['\n', '\r']) => Some(value.clone()),
        _ => None,
    }
}

fn set_field(item: &mut Value, key: &str, text: &str) -> Result<()> {
    let object = item.as_object_mut().context("Expected a configuration")?;
    if text.trim().is_empty() {
        object.remove(key);
        return Ok(());
    }
    let value = match key {
        "port" => json!(
            text.parse::<std::num::NonZeroU16>()
                .context("Enter a port from 1 to 65535")?
        ),
        "args" | "env" => {
            let parts = ShellKind::Posix
                .split(text)
                .context("Check quotes in arguments or environment")?;
            if key == "args" {
                json!(parts)
            } else {
                let mut env = serde_json::Map::new();
                for part in parts {
                    let (name, value) = part
                        .split_once('=')
                        .context("Use NAME=value for environment variables")?;
                    ensure!(
                        !name.is_empty()
                            && !name.contains(char::is_whitespace)
                            && !env.contains_key(name),
                        "Invalid or duplicate environment name: {name}"
                    );
                    env.insert(name.into(), json!(value));
                }
                Value::Object(env)
            }
        }
        _ => json!(text),
    };
    object.insert(key.into(), value);
    Ok(())
}

fn validate(item: &Value, debug: bool, others: &[Value], index: Option<usize>) -> Result<()> {
    let name = item
        .get("label")
        .and_then(Value::as_str)
        .context("Enter a name")?;
    ensure!(!name.trim().is_empty(), "Enter a name");
    ensure!(
        !others.iter().enumerate().any(|(i, other)| Some(i) != index
            && other.get("label").and_then(Value::as_str) == Some(name)),
        "This name is already in use"
    );
    if debug {
        let scenario: DebugScenario = serde_json::from_value(item.clone())
            .context("Check the debug adapter and build settings")?;
        ensure!(
            !scenario.adapter.trim().is_empty(),
            "Choose a debug adapter"
        );
        ensure!(
            item.get("program").is_some()
                || item.get("build").is_some()
                || item
                    .get("request")
                    .is_some_and(|request| request != "launch")
                || item.get("mainClass").is_some()
                || item.get("module").is_some(),
            "Enter a program or a build task"
        );
    } else {
        let task: TaskTemplate = serde_json::from_value(item.clone()).context("Enter a command")?;
        ensure!(!task.command.trim().is_empty(), "Enter a command");
        let unknown = task.unknown_variables();
        ensure!(
            unknown.is_empty(),
            "Unknown variables: {}",
            unknown.join(", ")
        );
    }
    Ok(())
}

struct Field {
    key: &'static str,
    initial: String,
    input: Entity<InputField>,
}

struct ConfigEditor {
    controls: WeakEntity<Controls>,
    project: Entity<Project>,
    path: ProjectPath,
    root: PathBuf,
    original: Option<String>,
    document: Document,
    debug: bool,
    index: Option<usize>,
    draft: Option<Value>,
    fields: Vec<Field>,
    filter: Entity<InputField>,
    _subscription: gpui::Subscription,
    templates: Vec<templates::Template>,
    adapter: String,
    focus: FocusHandle,
    error: Option<String>,
    saving: bool,
}

pub(super) fn check_buffer(project: &Project, path: &ProjectPath, cx: &App) -> Result<()> {
    ensure!(
        project.is_local() && !project.is_read_only(cx),
        "The form requires a writable local project. Use the JSON menu for remote files."
    );
    ensure!(
        !project
            .get_open_buffer(path, cx)
            .is_some_and(|buffer| buffer.read(cx).is_dirty() || buffer.read(cx).has_conflict()),
        "Save or revert the open configuration file first."
    );
    Ok(())
}

pub(super) fn open(
    controls: &Controls,
    debug: bool,
    window: &mut Window,
    cx: &mut Context<Controls>,
) {
    let Some(workspace) = controls.workspace.upgrade() else {
        return;
    };
    let project = workspace.read(cx).project().clone();
    let tree = active_tree(workspace.read(cx), cx);
    let selected = controls
        .selected
        .clone()
        .filter(|key| key.debug == debug && key.root.is_some());
    let fs = project.read(cx).fs().clone();
    cx.spawn_in(window, async move |owner, cx| {
        let tree = tree.context("Open a project folder first")?;
        let (root, path) = tree.read_with(cx, |tree, _| {
            let relative = if debug {
                paths::local_debug_file_relative_path()
            } else {
                paths::local_tasks_file_relative_path()
            };
            (
                tree.abs_path().to_path_buf(),
                ProjectPath {
                    worktree_id: tree.id(),
                    path: relative.into(),
                },
            )
        });
        project.read_with(cx, |project, cx| check_buffer(project, &path, cx))?;
        let file = root.join(path.path.as_std_path());
        let original = if fs.metadata(&file).await?.is_some() {
            Some(fs.load(&file).await?)
        } else {
            None
        };
        let document = Document::parse(
            original
                .clone()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| "[]\n".into()),
        )?;
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, move |window, cx| {
                let files = tree
                    .read(cx)
                    .child_entries(util::rel_path::RelPath::empty())
                    .map(|entry| entry.path.as_unix_str().to_owned())
                    .collect::<Vec<_>>();
                let filter = cx.new(|cx| {
                    let hint = settings::UiLanguage::label(cx, "Filter configurations");
                    InputField::new(window, cx, hint)
                });
                let weak = cx.weak_entity();
                let input = filter.read(cx).editor().clone();
                let subscription = input.subscribe(
                    Box::new(move |_, _, cx| {
                        weak.update(cx, |_: &mut ConfigEditor, cx| cx.notify())
                            .log_err();
                    }),
                    window,
                    cx,
                );
                let mut editor = ConfigEditor {
                    filter,
                    _subscription: subscription,
                    templates: templates::catalog(
                        debug,
                        &files,
                        project.read(cx).path_style(cx).is_windows(),
                    ),
                    controls: owner,
                    project,
                    path,
                    root,
                    original,
                    document,
                    debug,
                    index: None,
                    draft: None,
                    fields: Vec::new(),
                    adapter: String::new(),
                    focus: cx.focus_handle(),
                    error: None,
                    saving: false,
                };
                let index = selected
                    .and_then(|key| {
                        editor.document.items.iter().position(|item| {
                            item.get("label").and_then(Value::as_str) == Some(&key.label)
                        })
                    })
                    .unwrap_or_default();
                if editor.document.items.is_empty() {
                    editor.new_entry(window, cx);
                } else {
                    editor.load(index, window, cx);
                }
                editor
            });
        })?;
        anyhow::Ok(())
    })
    .detach_and_notify_err(controls.workspace.clone(), window, cx);
}

impl ConfigEditor {
    fn new_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let item = if self.debug {
            json!({"request":"launch"})
        } else {
            json!({})
        };
        self.populate(None, item, window, cx);
    }

    fn load(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.document.items.get(index).cloned() {
            self.populate(Some(index), item, window, cx);
        }
    }

    fn populate(
        &mut self,
        index: Option<usize>,
        item: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.index = index;
        self.error = None;
        self.adapter = item
            .get("adapter")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into();
        self.fields.clear();
        let executable = if self.debug
            && self.adapter == "Debugpy"
            && item.get("module").is_some()
            && item.get("program").is_none()
        {
            ("module", "Python module", "main")
        } else if self.debug && item.get("mainClass").is_some() && item.get("program").is_none() {
            ("mainClass", "Main class", "app.Main")
        } else if self.debug {
            ("program", "Program", "$ZED_WORKTREE_ROOT/target/debug/app")
        } else {
            ("command", "Command", "cargo")
        };
        for (key, label, hint) in [
            ("label", "Name", "Configuration name"),
            ("hostName", "Host", "127.0.0.1"),
            ("port", "Port", "5005"),
            executable,
            ("python", "Python", "python3"),
            ("args", "Arguments", "--port 8080  'two words'"),
            ("cwd", "Working directory", "$ZED_WORKTREE_ROOT"),
            ("env", "Environment variables", "RUST_LOG=info  MODE=dev"),
            ("build", "Before launch · task name", "Build storefront"),
        ] {
            if key == "python" && (!self.debug || self.adapter != "Debugpy")
                || matches!(key, "hostName" | "port")
                    && (!self.debug
                        || item.get(key).is_none()
                        || item.get("request").and_then(Value::as_str) != Some("attach"))
                || key == "build" && !self.debug
                || self.debug
                    && item
                        .get("request")
                        .is_some_and(|request| request == "attach")
                    && !matches!(key, "label" | "hostName" | "port")
            {
                continue;
            }
            let Some(initial) = display_value(key, item.get(key)) else {
                continue;
            };
            let initial = if matches!(key, "command" | "python") && initial == templates::PYTHON {
                settings::UiLanguage::label(cx, "Python · Project interpreter").to_owned()
            } else {
                initial
            };
            let tab = self.fields.len() as isize + 1;
            let input = cx.new(|cx| {
                let hint = settings::UiLanguage::label(cx, hint);
                InputField::new(window, cx, hint)
                    .label(settings::UiLanguage::label(cx, label))
                    .tab_stop(true)
                    .tab_index(tab)
            });
            input.update(cx, |input, cx| input.set_text(&initial, window, cx));
            self.fields.push(Field {
                key,
                initial,
                input,
            });
        }
        self.draft = Some(item);
        cx.notify();
    }

    fn commit(&mut self, cx: &App) -> Result<()> {
        let Some(mut item) = self.draft.clone() else {
            return Ok(());
        };
        for field in &self.fields {
            let text = field.input.read(cx).text(cx);
            if text.trim().is_empty()
                && matches!(field.key, "port" | "hostName" | "mainClass" | "module")
            {
                anyhow::bail!("Fill in the required field: {}", field.key);
            }
            if text != field.initial {
                let text = if matches!(field.key, "command" | "python")
                    && text == settings::UiLanguage::label(cx, "Python · Project interpreter")
                {
                    templates::PYTHON
                } else {
                    &text
                };
                set_field(&mut item, field.key, text)?;
            }
        }
        if self.debug {
            ensure!(!self.adapter.is_empty(), "Choose a debug adapter");
            set_field(&mut item, "adapter", &self.adapter)?;
        }
        if self.index.and_then(|index| self.document.items.get(index)) == Some(&item) {
            return Ok(());
        }
        validate(&item, self.debug, &self.document.items, self.index)?;
        let index = self.index.unwrap_or(self.document.items.len());
        self.document.change(self.index, Some(item))?;
        self.index = Some(index);
        Ok(())
    }

    fn transition(
        &mut self,
        action: Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if self.saving {
            return Ok(());
        }
        self.error = None;
        cx.notify();
        if matches!(action, Edit::Delete) {
            if let Some(index) = self.index {
                self.document.change(Some(index), None)?;
            }
            let next = self
                .index
                .unwrap_or_default()
                .min(self.document.items.len().saturating_sub(1));
            self.draft = None;
            self.index = None;
            self.fields.clear();
            self.load(next, window, cx);
            return Ok(());
        }
        let blank = self.index.is_none()
            && self
                .fields
                .iter()
                .all(|field| field.initial.is_empty() && field.input.read(cx).text(cx).is_empty())
            && self.adapter.is_empty();
        if !blank || matches!(action, Edit::Save | Edit::Copy) {
            self.commit(cx)?;
        }
        match action {
            Edit::Template(index) => {
                let template = self
                    .templates
                    .get(index)
                    .context("Select a configuration")?;
                let mut value = template.value.clone();
                value["label"] = json!(templates::unique_name(template.name, &self.document.items));
                self.populate(None, value, window, cx);
            }
            Edit::New => self.new_entry(window, cx),
            Edit::Load(index) => self.load(index, window, cx),
            Edit::Copy => {
                let mut item = self
                    .index
                    .and_then(|index| self.document.items.get(index))
                    .context("Select a configuration")?
                    .clone();
                let label = item
                    .get("label")
                    .and_then(Value::as_str)
                    .context("Name required")?;
                let name = templates::unique_name(&format!("{label} copy"), &self.document.items);
                set_field(&mut item, "label", &name)?;
                self.populate(None, item, window, cx);
            }
            Edit::Save => self.save(window, cx)?,
            Edit::Delete => {}
        }
        Ok(())
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let project = self.project.read(cx);
        check_buffer(project, &self.path, cx)?;
        let fs = project.fs().clone();
        let file = self.root.join(self.path.path.as_std_path());
        let original = self.original.clone();
        let text = self.document.text.clone();
        let project = self.project.clone();
        let path = self.path.clone();
        self.saving = true;
        cx.spawn_in(window, async move |editor, cx| {
            let outcome: Result<()> = async {
                let folder = file.parent().context("Missing settings directory")?;
                if let Some(metadata) = fs.metadata(folder).await? {
                    ensure!(
                        metadata.is_dir && !metadata.is_symlink,
                        "Open the linked settings directory in JSON instead"
                    );
                } else {
                    fs.create_dir(folder).await?;
                }
                let latest = if let Some(metadata) = fs.metadata(&file).await? {
                    ensure!(
                        !metadata.is_symlink && metadata.is_writable,
                        "Cannot overwrite a linked or read-only file"
                    );
                    Some(fs.load(&file).await?)
                } else {
                    None
                };
                ensure!(
                    latest == original,
                    "File changed on disk. Reopen the form before saving."
                );
                project.read_with(cx, |project, cx| check_buffer(project, &path, cx))?;
                if original.as_ref() != Some(&text) {
                    fs.atomic_write(file, text).await?;
                }
                Ok(())
            }
            .await;
            editor
                .update_in(cx, |editor, window, cx| {
                    editor.saving = false;
                    if let Err(error) = outcome {
                        editor.error = Some(format!("{error:#}"));
                        cx.notify();
                        return;
                    }
                    let selected = editor
                        .index
                        .and_then(|index| editor.document.items.get(index))
                        .and_then(|item| item.get("label")?.as_str())
                        .map(|label| Key {
                            debug: editor.debug,
                            label: label.to_owned(),
                            root: Some(editor.root.clone()),
                            source: PathBuf::from(paths::local_settings_folder_name()),
                        });
                    editor
                        .controls
                        .update(cx, |controls, cx| controls.select(selected, window, cx))
                        .log_err();
                    cx.emit(DismissEvent);
                })
                .log_err();
        })
        .detach();
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Edit {
    Template(usize),
    New,
    Copy,
    Delete,
    Load(usize),
    Save,
}

impl EventEmitter<DismissEvent> for ConfigEditor {}
impl Focusable for ConfigEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl ModalView for ConfigEditor {
    fn fade_out_background(&self) -> bool {
        true
    }
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        DismissDecision::Dismiss(!self.saving)
    }
}

fn localized_configuration_error(error: &str, language: settings::UiLanguage) -> String {
    if let Some((message, detail)) = error.split_once(": ") {
        return format!("{}: {detail}", language.translate(message));
    }
    language.translate(error).to_owned()
}

impl Render for ConfigEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let border = colors.border;
        let enabled = self.draft.is_some();
        let owner = cx.weak_entity();
        let entries = self
            .templates
            .iter()
            .map(|template| (template.name, template.recommended))
            .collect::<Vec<_>>();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, cx| {
            let mut group = None;
            for (index, (name, recommended)) in entries.into_iter().enumerate() {
                if group != Some(recommended) {
                    menu = menu.header(settings::UiLanguage::label(
                        cx,
                        if recommended {
                            "Detected in project"
                        } else {
                            "Other templates"
                        },
                    ));
                    group = Some(recommended);
                }
                let owner = owner.clone();
                menu = menu.entry(name, None, move |window, cx| {
                    owner
                        .update(cx, |editor, cx| {
                            if let Err(error) = editor.transition(Edit::Template(index), window, cx)
                            {
                                editor.error = Some(format!("{error:#}"));
                                cx.notify();
                            }
                        })
                        .log_err();
                });
            }
            menu
        });
        let button = |title: &'static str, action: Edit| {
            Button::new(title, settings::UiLanguage::label(cx, title))
                .disabled(self.saving || (!enabled && matches!(action, Edit::Delete | Edit::Copy)))
                .on_click(cx.listener(move |editor, _, window, cx| {
                    if let Err(error) = editor.transition(action, window, cx) {
                        editor.error = Some(format!("{error:#}"));
                        cx.notify();
                    }
                }))
        };
        let mut list = v_flex()
            .id("configs")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let query = self.filter.read(cx).text(cx).trim().to_lowercase();
        let mut rows = Vec::new();
        for (index, item) in self.document.items.iter().enumerate() {
            let tool = item
                .get(if self.debug { "adapter" } else { "command" })
                .and_then(Value::as_str)
                .unwrap_or_default();
            let name = item
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Unnamed")
                .to_string();
            if !name.to_lowercase().contains(&query) && !tool.to_lowercase().contains(&query) {
                continue;
            }
            let group = match tool {
                templates::PYTHON | "python" | "python3" => "Python",
                "cargo" => "Cargo",
                "gradle" | "./gradlew" | ".\\gradlew.bat" => "Gradle",
                "mvn" => "Maven",
                "npm" | "node" => "Node.js",
                "go" => "Go",
                "docker" => "Docker",
                name if self.debug => name,
                _ => settings::UiLanguage::label(cx, "Run"),
            };
            rows.push((group, index, name));
        }
        let grouped = rows
            .iter()
            .any(|(group, _, _)| rows.first().is_some_and(|first| first.0 != *group));
        if grouped {
            rows.sort_by_key(|row| row.0);
        }
        let mut previous = None;
        for (group, index, name) in rows {
            if grouped && previous != Some(group) {
                list = list.child(
                    div().px_2().pt_2().child(
                        Label::new(group.to_owned())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                );
                previous = Some(group);
            }
            list = list.child(
                ListItem::new(index)
                    .inset(true)
                    .toggle_state(self.index == Some(index))
                    .child(Label::new(name).truncate())
                    .on_click(cx.listener(move |editor, _, window, cx| {
                        if let Err(error) = editor.transition(Edit::Load(index), window, cx) {
                            editor.error = Some(format!("{error:#}"));
                            cx.notify();
                        }
                    })),
            );
        }
        if self.index.is_none() && enabled {
            list = list.child(
                div().px_2().child(
                    Label::new(settings::UiLanguage::label(cx, "New configuration"))
                        .color(Color::Accent),
                ),
            );
        }
        let side = v_flex()
            .w(rems(15.)
                .to_pixels(window.rem_size())
                .min(window.viewport_size().width * 0.39))
            .h_full()
            .bg(colors.panel_background)
            .border_r_1()
            .border_color(border)
            .child(
                h_flex()
                    .p_1()
                    .gap_1()
                    .child(button("Add", Edit::New))
                    .child(button("Copy", Edit::Copy))
                    .child(button("Delete", Edit::Delete)),
            )
            .child(list)
            .child(
                v_flex()
                    .p_2()
                    .gap_2()
                    .child(self.filter.clone())
                    .child(DropdownMenu::new(
                        "templates",
                        settings::UiLanguage::label(cx, "+ From template"),
                        menu,
                    )),
            );
        let save = button("Save", Edit::Save).style(ButtonStyle::Tinted(TintColor::Accent));
        let mut form = v_flex()
            .id("configuration-form")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .gap_2();
        for field in &self.fields {
            form = form.child(field.input.clone());
            if field.key == "command"
                && self.draft.as_ref().is_some_and(|item| {
                    matches!(
                        item.get("command").and_then(Value::as_str),
                        Some("npm" | "pnpm" | "yarn")
                    ) && matches!(
                        item.get("args")
                            .and_then(Value::as_array)
                            .and_then(|args| args.first())
                            .and_then(Value::as_str),
                        Some("test" | "run")
                    )
                })
            {
                let input = field.input.clone();
                let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for name in ["npm", "pnpm", "yarn"] {
                        let input = input.clone();
                        menu = menu.entry(name, None, move |window, cx| {
                            input.update(cx, |field, cx| field.set_text(name, window, cx))
                        });
                    }
                    menu
                });
                form = form.child(h_flex().child(DropdownMenu::new(
                    "node-package-manager",
                    settings::UiLanguage::label(cx, "Package manager"),
                    menu,
                )));
            }
            if field.key == "python"
                || field.key == "command"
                    && self
                        .draft
                        .as_ref()
                        .and_then(|item| item.get("command"))
                        .and_then(Value::as_str)
                        .is_some_and(|command| {
                            matches!(
                                command,
                                templates::PYTHON
                                    | "python"
                                    | "python3"
                                    | ".venv/bin/python"
                                    | ".venv/Scripts/python.exe"
                            )
                        })
            {
                let input = field.input.clone();
                let windows = self.project.read(cx).path_style(cx).is_windows();
                let menu = ContextMenu::build(window, cx, move |mut menu, _, cx| {
                    for choice in [
                        settings::UiLanguage::label(cx, "Python · Project interpreter"),
                        if windows { "python" } else { "python3" },
                        if windows {
                            ".venv/Scripts/python.exe"
                        } else {
                            ".venv/bin/python"
                        },
                    ] {
                        let input = input.clone();
                        menu = menu.entry(choice, None, move |window, cx| {
                            input.update(cx, |field, cx| field.set_text(choice, window, cx))
                        });
                    }
                    menu
                });
                form = form.child(h_flex().child(DropdownMenu::new(
                    "python-environment",
                    settings::UiLanguage::label(cx, "Interpreter / SDK…"),
                    menu,
                )));
            }
            if field.key == "build" {
                let mut tasks = Vec::new();
                if let Some(inventory) =
                    self.project.read(cx).task_store().read(cx).task_inventory()
                {
                    let inventory = inventory.read(cx);
                    tasks.extend(
                        inventory
                            .worktree_templates_from_settings(self.path.worktree_id)
                            .chain(inventory.global_templates_from_settings())
                            .map(|(_, task)| task.label),
                    );
                }
                tasks.sort();
                tasks.dedup();
                let input = field.input.clone();
                let menu = ContextMenu::build(window, cx, move |mut menu, _, cx| {
                    let clear = input.clone();
                    menu = menu.entry(
                        settings::UiLanguage::label(cx, "None"),
                        None,
                        move |window, cx| clear.update(cx, |field, cx| field.clear(window, cx)),
                    );
                    for task in tasks {
                        let input = input.clone();
                        menu = menu.entry(task.clone(), None, move |window, cx| {
                            input.update(cx, |field, cx| field.set_text(&task, window, cx))
                        });
                    }
                    menu
                });
                form = form.child(h_flex().child(DropdownMenu::new(
                    "build-task",
                    settings::UiLanguage::label(cx, "Choose a task"),
                    menu,
                )));
            }
            if field.key == "label" && self.debug {
                let registry = DapRegistry::global(cx);
                let mut names = registry.enumerate_adapters::<Vec<DebugAdapterName>>();
                names.sort_by(|left, right| left.0.cmp(&right.0));
                let options = names
                    .into_iter()
                    .map(|name| {
                        let label = registry
                            .adapter_language(&name.0)
                            .map(|language| format!("{language} · {}", name.0))
                            .unwrap_or_else(|| name.0.to_string());
                        (label, name.0.to_string())
                    })
                    .collect::<Vec<_>>();
                let title = options
                    .iter()
                    .find(|(_, name)| name == &self.adapter)
                    .map(|(label, _)| label.clone())
                    .unwrap_or_else(|| {
                        if self.adapter.is_empty() {
                            settings::UiLanguage::label(cx, "Choose adapter").into()
                        } else {
                            self.adapter.clone()
                        }
                    });
                let owner = cx.weak_entity();
                let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for (label, name) in options {
                        let owner = owner.clone();
                        menu = menu.entry(label, None, move |_, cx| {
                            owner
                                .update(cx, |editor, cx| {
                                    editor.adapter = name.clone();
                                    cx.notify();
                                })
                                .log_err();
                        });
                    }
                    menu
                });
                form = form.child(
                    h_flex()
                        .gap_2()
                        .child(
                            Label::new(settings::UiLanguage::label(cx, "Debugger"))
                                .size(LabelSize::Small),
                        )
                        .child(DropdownMenu::new("adapter", title, menu)),
                );
            }
        }
        if self.draft.as_ref().is_some_and(|value| {
            value.get("command").and_then(Value::as_str) == Some(templates::PYTHON)
                || value.get("adapter").and_then(Value::as_str) == Some("Debugpy")
                    && value.get("python").and_then(Value::as_str) == Some(templates::PYTHON)
        }) {
            form = form.child(
                Label::new(settings::UiLanguage::label(
                    cx,
                    "Python environment · Run / Debug → Interpreter / SDK…",
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            );
        }
        if !enabled {
            form = form.child(Label::new(settings::UiLanguage::label(
                cx,
                "Add a configuration or save to remove the last entry.",
            )));
        }
        if self
            .draft
            .as_ref()
            .is_some_and(|item| item.get("build").is_some_and(Value::is_object))
        {
            form = form.child(
                Label::new(settings::UiLanguage::label(
                    cx,
                    "Before launch · inline build preserved in debug.json",
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            );
        }
        let size = window.viewport_size();
        v_flex()
            .track_focus(&self.focus)
            .key_context("RunConfigurations")
            .w(size.width.min(px(840.)) * 0.95)
            .h((size.height * 0.78).min(px(610.)))
            .elevation_3(cx)
            .map(|surface| ui::studio::popup(surface, cx))
            .overflow_hidden()
            .on_action(cx.listener(|editor, _: &menu::Cancel, _, cx| {
                if !editor.saving {
                    cx.emit(DismissEvent)
                }
            }))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .justify_between()
                    .map(|bar| ui::studio::dialog_bar(bar, cx))
                    .border_b_1()
                    .border_color(border)
                    .child(Label::new(if self.debug {
                        settings::UiLanguage::label(cx, "Debug Configurations")
                    } else {
                        settings::UiLanguage::label(cx, "Run Configurations")
                    }))
                    .child(
                        Label::new(self.path.path.as_unix_str().to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(h_flex().flex_1().min_h_0().child(side).child(form))
            .child(
                h_flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .map(|bar| ui::studio::dialog_bar(bar, cx))
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when_some(self.error.clone(), |this, error| {
                                this.child(
                                    Label::new(localized_configuration_error(
                                        &error,
                                        settings::UiLanguage::current(cx),
                                    ))
                                    .color(Color::Error)
                                    .size(LabelSize::Small),
                                )
                            }),
                    )
                    .child(
                        Button::new("cancel", settings::UiLanguage::label(cx, "Cancel"))
                            .disabled(self.saving)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(save),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_match_zed_schemas_and_round_trip() -> Result<()> {
        for debug in [false, true] {
            let mut document = Document::parse("[]".into())?;
            for template in templates::catalog(debug, &["manage.py".into()], false) {
                validate(&template.value, debug, &document.items, None)
                    .with_context(|| template.name)?;
                assert_eq!(template.recommended, template.name.starts_with("Python"));
                document.change(None, Some(template.value))?;
            }
            assert_eq!(document.items.len(), if debug { 10 } else { 28 });
            assert_eq!(Document::parse(document.text)?.items, document.items);
        }
        Ok(())
    }

    #[test]
    fn python_and_gradle_follow_project_tools() {
        for debug in [false, true] {
            for template in templates::catalog(debug, &["main.py".into()], false) {
                if template.name.starts_with("Python") {
                    let field = if debug { "python" } else { "command" };
                    assert_eq!(
                        template.value.get(field).and_then(Value::as_str),
                        Some(templates::PYTHON)
                    );
                }
            }
        }
        for (windows, command) in [(true, ".\\gradlew.bat"), (false, "./gradlew")] {
            let entries = templates::catalog(
                false,
                &[
                    "build.gradle.kts".into(),
                    "gradlew".into(),
                    "gradlew.bat".into(),
                ],
                windows,
            );
            assert!(entries.iter().any(|entry| entry.recommended
                && entry.value.get("command").and_then(Value::as_str) == Some(command)));
        }
    }

    #[test]
    fn copies_and_attach_ports_are_unambiguous() -> Result<()> {
        let items = [json!({"label":"app"}), json!({"label":"app (2)"})];
        assert_eq!(templates::unique_name("app", &items), "app (3)");
        let mut item = json!({});
        for invalid in ["0", "-1", "65536", "abc"] {
            assert!(set_field(&mut item, "port", invalid).is_err());
        }
        set_field(&mut item, "port", "5005")?;
        assert_eq!(item.get("port"), Some(&json!(5005)));
        Ok(())
    }

    #[test]
    fn configuration_errors_preserve_variable_names() {
        let message = "Unknown variables: Run, Debug";
        assert_eq!(
            localized_configuration_error(message, settings::UiLanguage::Russian),
            "Неизвестные переменные: Run, Debug"
        );
        assert_eq!(
            localized_configuration_error(message, settings::UiLanguage::English),
            message
        );
    }

    #[test]
    fn edit_preserves_comments_and_adapter_fields() -> Result<()> {
        let mut document = Document::parse(
            r#"// Project targets
[
  {
    "label": "App",
    // adapter settings
    "adapter": "GDB",
    "request": "launch",
    "build": {"command":"cargo","args":["build"]},
    "vendor": {"custom":true},
    "cwd": "/tmp",
  },
  {"label":"Other","adapter":"Custom"},
]
"#
            .into(),
        )?;
        let mut app = document.items.first().context("missing target")?.clone();
        set_field(&mut app, "label", "Renamed")?;
        set_field(&mut app, "cwd", "")?;
        set_field(&mut app, "env", "MODE=debug 'USER_LABEL=two words'")?;
        validate(&app, true, &document.items, Some(0))?;
        document.change(Some(0), Some(app))?;
        for preserved in [
            "// Project targets",
            "// adapter settings",
            r#""vendor": {"custom":true}"#,
            r#""build": {"command":"cargo","args":["build"]}"#,
        ] {
            assert!(document.text.contains(preserved), "{}", document.text);
        }
        Ok(())
    }

    #[test]
    fn append_copy_and_delete() -> Result<()> {
        let mut document = Document::parse("// Tasks\n[]\n".into())?;
        let mut task = json!({"label":"Test","command":"cargo"});
        document.change(None, Some(task.clone()))?;
        assert!(validate(&task, false, &document.items, None).is_err());
        set_field(&mut task, "label", "Test copy")?;
        validate(&task, false, &document.items, None)?;
        document.change(None, Some(task.clone()))?;
        document.change(Some(0), None)?;
        assert_eq!(document.items, vec![task]);
        document.change(Some(0), None)?;
        assert!(document.items.is_empty());
        assert!(document.text.contains("// Tasks"));
        Ok(())
    }

    #[test]
    fn quoted_values_and_validation() -> Result<()> {
        for (key, value) in [
            (
                "args",
                json!(["test", "a b", "", "$ZED_FILE", "it's", "C:\\work"]),
            ),
            ("env", json!({"TAG":"a b=c","EMPTY":""})),
        ] {
            let mut item = json!({});
            let text = display_value(key, Some(&value)).context("missing value")?;
            set_field(&mut item, key, &text)?;
            assert_eq!(item.get(key), Some(&value));
        }
        assert!(set_field(&mut json!({}), "env", "X=1 X=2").is_err());
        assert!(set_field(&mut json!({}), "args", "'unfinished").is_err());
        assert!(validate(&json!({"label":"Test"}), false, &[], None).is_err());
        assert!(
            validate(
                &json!({"label":"Test","adapter":"GDB","request":"launch"}),
                true,
                &[],
                None
            )
            .is_err()
        );
        Ok(())
    }
}
