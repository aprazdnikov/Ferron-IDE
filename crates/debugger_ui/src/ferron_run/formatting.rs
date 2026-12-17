use super::sdk::{self, Kind};
use anyhow::{Context as _, Result, bail, ensure};
use buffer_diff::BufferDiff;
use collections::HashMap;
use editor::{Editor, SelectionEffects, scroll::Autoscroll};
use futures::AsyncWriteExt as _;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, WeakEntity};
use language::{Buffer, Diff, language_settings::LanguageSettings};
use project::{Project, ProjectItem, ProjectPath};
use settings::{Formatter, SettingsStore, UiLanguage};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use ui::prelude::*;
use util::{
    ResultExt as _,
    command::{Stdio, new_command},
};
use workspace::{
    ModalView, Toast, Workspace, ferron::PreviewFormat, notifications::NotificationId,
};

struct Recipe {
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
    file: PathBuf,
    root: PathBuf,
    source: String,
    external: bool,
    trim: bool,
    newline: bool,
}

fn nearest(root: &Path, file: &Path, names: &[&str]) -> Option<PathBuf> {
    file.parent()?
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
        .find_map(|dir| {
            names
                .iter()
                .map(|name| dir.join(name))
                .find(|path| path.is_file())
        })
}

impl Recipe {
    fn for_buffer(
        buffer: &Buffer,
        location: &ProjectPath,
        root: PathBuf,
        file: PathBuf,
        cx: &App,
    ) -> Result<Self> {
        let settings = LanguageSettings::for_buffer(buffer, cx);
        let properties = cx
            .global::<SettingsStore>()
            .editorconfig_store
            .read(cx)
            .properties(location.worktree_id, &location.path);
        let language = UiLanguage::current(cx);
        let source = if properties
            .as_ref()
            .is_some_and(|properties| !properties.is_empty())
        {
            ".editorconfig"
        } else {
            language.translate("Editor settings")
        };
        let indent = language.translate(if settings.hard_tabs { "Tabs" } else { "Spaces" });
        let mut recipe = Self {
            command: String::new(),
            external: matches!(settings.formatter.as_ref(), [Formatter::External { .. }]),
            args: vec![],
            env: HashMap::default(),
            file,
            root,
            source: format!("{source}   ·   {indent} {}", settings.tab_size),
            trim: settings.remove_trailing_whitespace_on_save,
            newline: settings.ensure_final_newline_on_save,
        };
        let path = recipe.file.to_string_lossy().to_string();
        let kind = sdk::KINDS.into_iter().find(|kind| kind.handles(&path));
        if let Some(kind) = kind.filter(|kind| *kind != Kind::Python) {
            let directory = recipe.file.parent().context("Missing directory")?;
            if let Some((_, sdk)) =
                sdk::assignment(&recipe.root, directory, |dir| kind.read(dir, cx))?
            {
                kind.set_env(&sdk, &mut recipe.env)?;
            }
        }
        let unsupported = language.translate("No compatible preview formatter for this file");
        let (command, args) = match settings.formatter.as_ref() {
            [Formatter::External { command, arguments }] => {
                let args: Vec<String> = arguments
                    .iter()
                    .flatten()
                    .map(|arg| arg.replace("{buffer_path}", &path))
                    .collect();
                ensure!(
                    !args.iter().any(|arg| matches!(
                        arg.as_str(),
                        "--write" | "-w" | "--in-place" | "-i" | "--replace" | "-r" | "--fix"
                    )),
                    "{unsupported}"
                );
                (command.as_str(), args)
            }
            [
                Formatter::LanguageServer(settings::LanguageServerFormatterSpecifier::Specific {
                    name,
                }),
            ] if name == "ruff" => (
                "ruff",
                vec!["format".into(), "--stdin-filename".into(), path, "-".into()],
            ),
            [Formatter::Prettier] => ("prettier", vec!["--stdin-filepath".into(), path]),
            [Formatter::Auto] => match recipe
                .file
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
            {
                "rs" => ("rustfmt", vec!["--emit".into(), "stdout".into()]),
                "py" | "pyi" | "pyw" => (
                    "ruff",
                    vec!["format".into(), "--stdin-filename".into(), path, "-".into()],
                ),
                "go" => ("gofmt", vec![]),
                "java" => ("google-java-format", vec!["-".into()]),
                "kt" | "kts" => (
                    "ktlint",
                    vec![
                        "--log-level=error".into(),
                        "--format".into(),
                        "--stdin".into(),
                        format!("--stdin-path={path}"),
                    ],
                ),
                "js" | "jsx" | "ts" | "tsx" | "cjs" | "mjs" | "mts" | "cts" | "json" | "jsonc"
                | "css" | "scss" | "html" | "vue" | "yaml" | "yml" | "md" => {
                    ("prettier", vec!["--stdin-filepath".into(), path])
                }
                _ => bail!("{unsupported}"),
            },
            _ => bail!("{unsupported}"),
        };
        recipe.command = command.to_owned();
        recipe.args = args;
        if command == "rustfmt"
            && matches!(settings.formatter.as_ref(), [Formatter::Auto])
            && let Some(properties) = properties
        {
            for (key, value) in [
                ("indent_size", format!("tab_spaces={}", settings.tab_size)),
                ("indent_style", format!("hard_tabs={}", settings.hard_tabs)),
                (
                    "max_line_length",
                    format!("max_width={}", settings.preferred_line_length),
                ),
            ] {
                if properties.iter().any(|(name, _)| name == key) {
                    recipe.args.extend(["--config".into(), value]);
                }
            }
        }
        Ok(recipe)
    }

    fn resolve(&mut self) {
        if self.external {
            return;
        }
        let lookup = |names: &[&str]| nearest(&self.root, &self.file, names);
        let config = match self.command.as_str() {
            "rustfmt" => {
                let config = lookup(&["rustfmt.toml", ".rustfmt.toml"]);
                if let Some(manifest) = lookup(&["Cargo.toml"])
                    && !self.args.iter().any(|arg| arg.starts_with("--edition"))
                    && let Ok(text) = std::fs::read_to_string(manifest)
                    && let Ok(cargo) = text.parse::<toml::Table>()
                    && let Some(edition) = cargo
                        .get("package")
                        .and_then(|package| package.get("edition"))
                        .and_then(|edition| edition.as_str())
                {
                    self.args.extend(["--edition".into(), edition.into()]);
                }
                config
            }
            "ruff" => lookup(&[".ruff.toml", "ruff.toml", "pyproject.toml"]).filter(|file| {
                !file.ends_with("pyproject.toml")
                    || std::fs::read_to_string(file)
                        .ok()
                        .and_then(|text| text.parse::<toml::Table>().ok())
                        .is_some_and(|table| {
                            table
                                .get("tool")
                                .and_then(|tool| tool.get("ruff"))
                                .is_some()
                        })
            }),
            "prettier" => lookup(&[
                ".prettierrc",
                ".prettierrc.json",
                ".prettierrc.yml",
                ".prettierrc.yaml",
                ".prettierrc.js",
                "prettier.config.js",
                "prettier.config.cjs",
                "prettier.config.mjs",
            ]),
            _ => None,
        };
        if let Some(config) =
            config.and_then(|path| path.strip_prefix(&self.root).ok().map(Path::to_owned))
        {
            self.source
                .push_str(&format!("   ·   {}", config.display()));
        }
        if self.command == "prettier" {
            let script = lookup(&[
                "node_modules/prettier/bin/prettier.cjs",
                "node_modules/prettier/bin-prettier.js",
            ])
            .unwrap_or_else(|| {
                paths::default_prettier_dir().join("node_modules/prettier/bin/prettier.cjs")
            });
            if script.is_file() {
                self.command = "node".into();
                self.args.insert(0, script.to_string_lossy().into_owned());
            }
        } else if self.command == "ruff" {
            let executable = if cfg!(windows) {
                ".venv/Scripts/ruff.exe"
            } else {
                ".venv/bin/ruff"
            };
            if let Some(path) = lookup(&[executable]) {
                self.command = path.to_string_lossy().into_owned();
            }
        }
    }

    async fn format(mut self, input: String, missing: &'static str) -> Result<(String, String)> {
        if input.trim().is_empty() {
            return Ok((input, self.source));
        }
        self.resolve();
        let mut child = new_command(&self.command)
            .args(&self.args)
            .envs(&self.env)
            .current_dir(self.file.parent().context("Missing directory")?)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("{missing} · {}", self.command))?;
        let mut stdin = child.stdin.take().context("stdin")?;
        let write = async move {
            let result = stdin.write_all(input.as_bytes()).await;
            drop(stdin);
            result
        };
        let (written, output) = futures::join!(write, child.output());
        let output = output?;
        ensure!(
            output.status.success(),
            "{} · {}\n{}",
            self.command,
            output.status,
            String::from_utf8_lossy(&output.stderr)
                .trim()
                .chars()
                .take(500)
                .collect::<String>()
        );
        written?;
        ensure!(
            output.stdout.len() <= 8 * 1024 * 1024,
            "{} · 8 MiB",
            self.command
        );
        let mut result = String::from_utf8(output.stdout)?;
        ensure!(!result.trim().is_empty(), "{} · empty output", self.command);
        language::LineEnding::normalize(&mut result);
        if self.trim {
            result = result
                .split('\n')
                .map(|line| line.trim_end_matches([' ', '\t']))
                .collect::<Vec<_>>()
                .join("\n");
        }
        if self.newline && !result.ends_with('\n') {
            result.push('\n');
        }
        Ok((result, self.source))
    }
}

struct Preview {
    focus: FocusHandle,
    owner: WeakEntity<Workspace>,
    project: Entity<Project>,
    buffer: Entity<Buffer>,
    location: ProjectPath,
    name: String,
    rule: String,
    details: String,
    viewer: Option<Entity<Editor>>,
    edits: Option<Diff>,
    rows: Vec<text::Point>,
    index: usize,
    message: Option<String>,
    pending: Option<gpui::Task<()>>,
}

pub(super) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &PreviewFormat, window, cx| {
            if let Err(error) = open(workspace, window, cx) {
                workspace.show_error(error, cx);
            }
        });
    })
    .detach();
}

fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) -> Result<()> {
    let invalid = UiLanguage::label(cx, "Open a writable file in a trusted local project");
    let project = workspace.project().clone();
    ensure!(sdk::trusted(project.read(cx), cx), "{invalid}");
    let editor = workspace
        .active_item(cx)
        .and_then(|item| item.downcast::<Editor>())
        .context(invalid)?;
    let editor = editor.read(cx);
    ensure!(!editor.read_only(cx), "{invalid}");
    let buffer = editor.buffer().read(cx).as_singleton().context(invalid)?;
    let source = buffer.read(cx);
    ensure!(!source.read_only() && !source.has_conflict(), "{invalid}");
    let location = source.project_path(cx).context(invalid)?;
    let tree = project
        .read(cx)
        .worktree_for_id(location.worktree_id, cx)
        .context(invalid)?;
    let file = tree.read(cx).absolutize(&location.path);
    let root = tree.read(cx).abs_path().to_path_buf();
    let recipe = Recipe::for_buffer(source, &location, root, file, cx)?;
    ensure!(
        source.len() <= 4 * 1024 * 1024,
        "{} · 4 MiB",
        UiLanguage::label(cx, "Preview changes")
    );
    let input = source.text();
    let version = source.version();
    let owner = workspace.weak_handle();
    workspace.toggle_modal(window, cx, move |window, cx: &mut Context<Preview>| {
        let mut preview = Preview {
            focus: cx.focus_handle(),
            owner,
            project,
            buffer: buffer.clone(),
            name: location.path.as_unix_str().to_string(),
            location,
            rule: recipe.command.clone(),
            details: recipe.source.clone(),
            viewer: None,
            edits: None,
            rows: Vec::new(),
            index: 0,
            message: None,
            pending: None,
        };
        let missing = UiLanguage::label(cx, "Formatter unavailable");
        let timeout = UiLanguage::label(cx, "Formatting timed out");
        let stale = UiLanguage::label(cx, "File or project changed. Reopen the preview.");
        let timer = cx.background_executor().timer(Duration::from_secs(20));
        preview.pending = Some(cx.spawn_in(window, async move |this, cx| {
            let result: Result<()> = async {
                let work = cx.background_spawn(async move { recipe.format(input, missing).await });
                let (formatted, details) = match futures::future::select(work, timer).await {
                    futures::future::Either::Left((result, _)) => result?,
                    _ => bail!("{timeout}"),
                };
                let (diff, old, syntax, registry) = buffer.read_with(cx, |buffer, cx| {
                    ensure!(version == buffer.version(), "{stale}");
                    Ok::<_, anyhow::Error>((
                        buffer.diff(formatted.clone(), cx),
                        buffer.text(),
                        buffer.language().cloned(),
                        buffer.language_registry(),
                    ))
                })?;
                let mut edits = diff.await;
                edits.line_ending = buffer.read_with(cx, |buffer, _| buffer.line_ending());
                let copy = cx.new(|cx| {
                    let mut copy = Buffer::local(formatted, cx);
                    if let Some(registry) = registry.clone() {
                        copy.set_language_registry(registry);
                    }
                    copy.set_language(syntax.clone(), cx);
                    copy
                });
                let snapshot = copy.read_with(cx, |buffer, _| buffer.text_snapshot());
                let changes = cx.new(|cx| BufferDiff::new(&snapshot, syntax, registry, cx));
                changes
                    .update(cx, |changes, cx| {
                        changes.set_base_text(Some(old.into()), snapshot.clone(), cx)
                    })
                    .await;
                this.update_in(cx, |this, window, cx| {
                    this.details = details;
                    this.rows = changes
                        .read(cx)
                        .snapshot(cx)
                        .hunks(&snapshot)
                        .map(|hunk| hunk.range.start.min(snapshot.max_point()))
                        .collect();
                    let viewer = cx.new(|cx| {
                        let mut editor = Editor::for_buffer(copy, None, window, cx);
                        editor.set_read_only(true);
                        editor.set_show_line_numbers(true, cx);
                        editor.set_show_code_actions(false, cx);
                        editor.set_show_breakpoints(false, cx);
                        editor.set_show_runnables(false, cx);
                        editor.set_show_diff_review_button(false, cx);
                        editor
                            .buffer()
                            .update(cx, |buffer, cx| buffer.add_diff(changes, cx));
                        editor.set_expand_all_diff_hunks(cx);
                        editor
                    });
                    this.viewer = Some(viewer);
                    if !edits.edits.is_empty() {
                        this.edits = Some(edits);
                    }
                    this.jump(0, window, cx);
                })?;
                Ok(())
            }
            .await;
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    this.message = Some(format!("{error:#}"));
                    cx.notify();
                })
                .log_err();
            }
        }));
        preview
    });
    Ok(())
}

impl Preview {
    fn jump(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.rows.is_empty() {
            self.index =
                (self.index as isize + delta).rem_euclid(self.rows.len() as isize) as usize;
            if let Some(row) = self.rows.get(self.index).copied()
                && let Some(viewer) = &self.viewer
            {
                viewer.update(cx, |editor, cx| {
                    editor.change_selections(
                        SelectionEffects::scroll(Autoscroll::newest()),
                        window,
                        cx,
                        |selections| {
                            selections.select_ranges([row..row]);
                        },
                    )
                });
            }
        }
        cx.notify();
    }
    fn apply(&mut self, cx: &mut Context<Self>) {
        let Some(edits) = self.edits.take() else {
            return;
        };
        let stale = UiLanguage::label(cx, "File or project changed. Reopen the preview.");
        let buffer = self.buffer.read(cx);
        if buffer.version() != edits.base_version
            || buffer.read_only()
            || buffer.has_conflict()
            || buffer.project_path(cx).as_ref() != Some(&self.location)
            || !sdk::trusted(self.project.read(cx), cx)
            || self
                .project
                .read(cx)
                .worktree_for_id(self.location.worktree_id, cx)
                .is_none()
        {
            self.viewer = None;
            self.message = Some(stale.into());
            cx.notify();
            return;
        }
        let transaction = self.buffer.update(cx, |buffer, cx| {
            buffer.finalize_last_transaction();
            let id = buffer.apply_diff(edits, cx);
            buffer.finalize_last_transaction();
            id
        });
        if let Some(transaction) = transaction
            && let Some(owner) = self.owner.upgrade()
        {
            let buffer = self.buffer.downgrade();
            let version = self.buffer.read(cx).version();
            let workspace = self.owner.clone();
            let toast = Toast::new(
                NotificationId::unique::<PreviewFormat>(),
                UiLanguage::label(cx, "Formatting applied"),
            )
            .on_click(UiLanguage::label(cx, "Undo formatting"), move |_, cx| {
                let undone = buffer.upgrade().is_some_and(|buffer| {
                    buffer.update(cx, |buffer, cx| {
                        !buffer.read_only()
                            && buffer.version() == version
                            && buffer.undo_transaction(transaction, cx)
                    })
                });
                if !undone && let Some(workspace) = workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.show_error(anyhow::anyhow!(stale), cx)
                    });
                }
            })
            .autohide();
            owner.update(cx, |workspace, cx| workspace.show_toast(toast, cx));
        }
        cx.emit(DismissEvent);
    }
}
impl Focusable for Preview {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl EventEmitter<DismissEvent> for Preview {}
impl ModalView for Preview {}
impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = UiLanguage::current(cx);
        let colors = cx.theme().colors().clone();
        let size = window.viewport_size();
        let count = self.rows.len();
        let state = if self.viewer.is_none() {
            lang.translate("Formatting…").to_string()
        } else if count == 0 {
            lang.translate("Code is already formatted").to_string()
        } else {
            format!(
                "{}  {} / {count}",
                lang.translate("Changes"),
                self.index + 1
            )
        };
        v_flex()
            .track_focus(&self.focus)
            .key_context("FerronFormatPreview")
            .w(size.width.min(px(1120.)) * 0.9)
            .h(size.height.min(px(790.)) * 0.88)
            .elevation_3(cx)
            .overflow_hidden()
            .bg(colors.panel_background)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.apply(cx)))
            .child(
                h_flex()
                    .px_4()
                    .h(px(44.))
                    .flex_none()
                    .gap_3()
                    .child(Label::new(lang.translate("Reformat Code")).weight(FontWeight::SEMIBOLD))
                    .child(Label::new(self.name.clone()).color(Color::Muted).truncate())
                    .child(div().flex_1())
                    .child(
                        IconButton::new("dismiss-format", IconName::Close)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(
                h_flex()
                    .px_4()
                    .gap_3()
                    .h(px(38.))
                    .flex_none()
                    .border_y_1()
                    .border_color(colors.border_variant)
                    .child(
                        Icon::new(IconName::Code)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Label::new(self.rule.clone()).weight(FontWeight::MEDIUM))
                    .child(
                        Label::new(self.details.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .child(div().flex_1())
                    .when(self.message.is_none(), |row| {
                        row.child(Label::new(state).size(LabelSize::Small))
                    })
                    .when(count > 1 && self.message.is_none(), |row| {
                        row.child(
                            IconButton::new("previous-format", IconName::ArrowUp).on_click(
                                cx.listener(|this, _, window, cx| this.jump(-1, window, cx)),
                            ),
                        )
                        .child(
                            IconButton::new("next-format", IconName::ArrowDown).on_click(
                                cx.listener(|this, _, window, cx| this.jump(1, window, cx)),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(colors.editor_background)
                    .when_some(self.viewer.clone(), |body, viewer| body.child(viewer))
                    .when_some(self.message.clone(), |body, message| {
                        body.p_4().child(Label::new(message).color(Color::Error))
                    }),
            )
            .child(
                h_flex()
                    .h(px(52.))
                    .px_4()
                    .gap_2()
                    .flex_none()
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .child(
                        Label::new(lang.translate("Preview changes"))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-format", lang.translate("Cancel"))
                            .width(px(90.))
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("apply-format", lang.translate("Apply"))
                            .width(px(104.))
                            .style(if self.edits.is_some() {
                                ButtonStyle::Tinted(ui::TintColor::Accent)
                            } else {
                                ButtonStyle::Outlined
                            })
                            .disabled(self.edits.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_module_rules_and_preserves_explicit_commands() -> Result<()> {
        let root = std::env::temp_dir().join(format!("ferron-format-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let module = root.join("app");
            std::fs::create_dir(&module)?;
            std::fs::write(root.join("rustfmt.toml"), "")?;
            std::fs::write(module.join(".rustfmt.toml"), "tab_spaces=2")?;
            std::fs::write(module.join("Cargo.toml"), "[package]\nedition='2024'")?;
            let mut recipe = Recipe {
                command: "rustfmt".into(),
                args: vec![],
                env: HashMap::default(),
                root: root.clone(),
                file: module.join("src/main.rs"),
                source: String::new(),
                trim: true,
                newline: true,
                external: true,
            };
            recipe.resolve();
            assert!(recipe.args.is_empty());
            recipe.external = false;
            recipe.resolve();
            assert_eq!(recipe.args, ["--edition", "2024"]);
            assert!(
                recipe.source.ends_with(
                    &Path::new("app")
                        .join(".rustfmt.toml")
                        .to_string_lossy()
                        .to_string()
                )
            );
            assert!(nearest(&module, &root.join("other/file.rs"), &["rustfmt.toml"]).is_none());
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }
}
