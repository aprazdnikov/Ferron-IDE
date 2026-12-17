use super::sdk::{self, Kind};
use anyhow::{Context as _, Result, ensure};
use editor::{
    Editor,
    code_context_menus::{CodeActionContents, CodeActionsItem},
    ferron_run::RunMenu,
};
use futures::channel::oneshot;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Task};
use language::Buffer;
use project::ProjectItem;
use settings::UiLanguage;
use std::path::{Path, PathBuf};
use task::{BuildTaskDefinition, TaskContext, VariableName};
use ui::{Tooltip, prelude::*};
use workspace::{ModalView, Workspace};

gpui::actions!(ferron, [RunFromCode]);

pub(super) fn init(cx: &mut App) {
    cx.set_global(RunMenu(open));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &RunFromCode, window, cx| {
            let found = workspace
                .active_item_as::<Editor>(cx)
                .is_some_and(|editor| {
                    editor.update(cx, |editor, cx| editor.run_from_code(window, cx))
                });
            if !found {
                workspace.show_error(
                    anyhow::anyhow!(UiLanguage::label(
                        cx,
                        "Place the cursor inside a runnable function, test or class"
                    )),
                    cx,
                );
            }
        });
    })
    .detach();
}

struct Profile {
    action: CodeActionsItem,
    mode: &'static str,
    cwd: PathBuf,
    tool: String,
}

fn test_command(command: &str) -> bool {
    command.split_whitespace().any(|token| {
        matches!(
            token.rsplit(['/', '\\']).next(),
            Some(
                "test"
                    | "pytest"
                    | "unittest"
                    | "jest"
                    | "vitest"
                    | "nextest"
                    | "--test"
                    | "junit"
                    | "testDebugUnitTest"
            )
        ) || token.ends_with(":test")
    })
}

fn profile(action: CodeActionsItem, context: &TaskContext, root: &Path) -> Option<Profile> {
    let (mode, cwd, tool) = match &action {
        CodeActionsItem::Task(_, task) => {
            let resolved = &task.resolved;
            let tags = &task.original_task().tags;
            let mode = if tags.iter().any(|tag| {
                tag.split(['-', '_'])
                    .any(|part| matches!(part, "test" | "pytest" | "junit"))
            }) || test_command(&resolved.command_label)
                || test_command(&task.resolved_label.to_lowercase())
            {
                "Test"
            } else {
                "Run"
            };
            (
                mode,
                resolved.cwd.clone(),
                resolved
                    .command
                    .as_deref()
                    .filter(|command| !command.contains([';', '\n']))
                    .or_else(|| tags.first().map(String::as_str))
                    .unwrap_or("Shell")
                    .to_owned(),
            )
        }
        CodeActionsItem::DebugScenario(scenario) => {
            let cwd = scenario
                .config
                .get("cwd")
                .and_then(|value| value.as_str())
                .or_else(|| match &scenario.build {
                    Some(BuildTaskDefinition::Template { task_template, .. }) => {
                        task_template.cwd.as_deref()
                    }
                    _ => None,
                })
                .and_then(|cwd| task::substitute_variables_in_str(cwd, context))
                .map(PathBuf::from);
            ("Debug", cwd, scenario.adapter.to_string())
        }
        _ => return None,
    };
    let cwd = cwd
        .or_else(|| context.cwd.clone())
        .map(|path| root.join(path))
        .unwrap_or_else(|| root.to_path_buf());
    Some(Profile {
        action,
        mode,
        cwd,
        tool,
    })
}

fn apply_sdk(profile: &mut Profile, kind: Kind, path: &Path, context: &TaskContext) -> Result<()> {
    let mut defaults = collections::HashMap::default();
    if let Some(paths) = context.project_env.get("PATH") {
        defaults.insert("PATH".into(), paths.clone());
    }
    kind.set_env(path, &mut defaults)?;
    match &mut profile.action {
        CodeActionsItem::Task(_, task) => {
            for (key, value) in defaults {
                if !task.original_task().env.contains_key(&key) {
                    task.resolved.env.insert(key, value);
                }
            }
        }
        CodeActionsItem::DebugScenario(scenario) => {
            if let Some(BuildTaskDefinition::Template { task_template, .. }) = &mut scenario.build {
                for (key, value) in defaults {
                    task_template.env.entry(key).or_insert(value);
                }
            }
            if let Some(config) = scenario.config.as_object_mut()
                && config.get("request").and_then(|value| value.as_str()) != Some("attach")
            {
                let key = match scenario.adapter.as_ref() {
                    "JavaScript" if kind == Kind::Node => Some("runtimeExecutable"),
                    "Java" if kind == Kind::Java => Some("javaExec"),
                    _ => None,
                };
                if let Some(key) = key {
                    config.entry(key).or_insert(serde_json::to_value(path)?);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn open(
    workspace: Entity<Workspace>,
    buffer: Entity<Buffer>,
    row: u32,
    actions: &CodeActionContents,
    context: &TaskContext,
    window: &mut Window,
    cx: &mut App,
) -> Task<Option<CodeActionsItem>> {
    let context = context.clone();
    let profiles: Vec<_> = (0..).map_while(|index| actions.get(index)).collect();
    let version = buffer.read(cx).version();
    window.spawn(cx, async move |cx| {
        let result: Result<Option<CodeActionsItem>> = async {
            let (location, root, kind, assigned, python) =
                workspace.read_with(cx, |workspace, cx| {
                    let project = workspace.project().read(cx);
                    ensure!(
                        sdk::trusted(project, cx) && workspace.can_schedule_tasks(cx),
                        "{}",
                        UiLanguage::label(cx, "Run configurations require a trusted project")
                    );
                    let location = buffer
                        .read(cx)
                        .project_path(cx)
                        .context("File unavailable")?;
                    let tree = project
                        .worktree_for_id(location.worktree_id, cx)
                        .context("Project unavailable")?;
                    let root = tree.read(cx).abs_path();
                    let file = tree.read(cx).absolutize(&location.path);
                    let kind = sdk::KINDS
                        .into_iter()
                        .find(|kind| kind.handles(location.path.as_unix_str()));
                    let assigned = if let Some(kind) = kind
                        && kind != Kind::Python
                    {
                        sdk::assignment(&root, file.parent().unwrap_or(&root), |folder| {
                            kind.read(folder, cx)
                        })?
                        .map(|(_, path)| path)
                    } else {
                        None
                    };
                    let python = (kind == Some(Kind::Python))
                        .then(|| project.active_toolchain(location.clone(), "Python".into(), cx));
                    anyhow::Ok((location, root, kind, assigned, python))
                })?;
            let mut profiles: Vec<_> = profiles
                .into_iter()
                .filter_map(|action| profile(action, &context, &root))
                .collect();
            if profiles.is_empty() {
                return Ok(None);
            }
            let python = if let Some(task) = python {
                task.await.map(|tool| PathBuf::from(tool.path.as_ref()))
            } else {
                None
            };
            let path = if let Some(path) = assigned.clone().or(python) {
                Some(path)
            } else if let Some(kind) = kind {
                let directory = root.join(location.path.as_std_path());
                let root = root.clone();
                cx.background_spawn(async move {
                    sdk::detected_path(kind, &root, directory.parent().unwrap_or(&root))
                })
                .await
            } else {
                None
            };
            if let (Some(kind), Some(path)) = (kind, assigned.as_deref()) {
                for entry in &mut profiles {
                    apply_sdk(entry, kind, path, &context)?;
                }
            }
            let symbol = context
                .task_variables
                .get(&VariableName::RunnableSymbol)
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    context
                        .task_variables
                        .get(&VariableName::Symbol)
                        .filter(|value| !value.is_empty())
                })
                .or_else(|| {
                    [
                        "java_method_name",
                        "java_class_name",
                        "kotlin_method_name",
                        "kotlin_class_name",
                    ]
                    .iter()
                    .find_map(|name| {
                        context
                            .task_variables
                            .get(&VariableName::Custom((*name).into()))
                    })
                })
                .unwrap_or_default()
                .to_owned();
            let (sender, receiver) = oneshot::channel();
            workspace.update_in(cx, |workspace, window, cx| {
                let stale =
                    UiLanguage::label(cx, "The launch target changed. Open the menu again.");
                ensure!(
                    buffer.read(cx).version() == version && !workspace.has_active_modal(window, cx),
                    "{stale}"
                );
                let sdk = path
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| UiLanguage::label(cx, "Automatic").into());
                let file = format!("{}:{}", location.path.as_unix_str(), row + 1);
                workspace.toggle_modal(window, cx, move |_, cx| Chooser {
                    focus: cx.focus_handle(),
                    profiles,
                    symbol,
                    file,
                    sdk,
                    index: 0,
                    sender: Some(sender),
                });
                anyhow::Ok(())
            })??;
            let Ok(action) = receiver.await else {
                return Ok(None);
            };
            workspace.read_with(cx, |workspace, cx| {
                let project = workspace.project().read(cx);
                let stale =
                    UiLanguage::label(cx, "The launch target changed. Open the menu again.");
                ensure!(
                    workspace.can_schedule_tasks(cx)
                        && sdk::trusted(project, cx)
                        && !buffer.read(cx).has_conflict()
                        && buffer.read(cx).version() == version
                        && buffer.read(cx).project_path(cx).as_ref() == Some(&location)
                        && workspace
                            .active_item_as::<Editor>(cx)
                            .and_then(|editor| editor.read(cx).active_buffer(cx))
                            .as_ref()
                            == Some(&buffer)
                        && project.worktree_for_id(location.worktree_id, cx).is_some(),
                    "{stale}"
                );
                if let Some(kind) = kind
                    && kind != Kind::Python
                {
                    let file = root.join(location.path.as_std_path());
                    let current = sdk::assignment(&root, file.parent().unwrap_or(&root), |dir| {
                        kind.read(dir, cx)
                    })?
                    .map(|(_, path)| path);
                    ensure!(assigned == current, "{stale}");
                    if let Some(path) = current {
                        ensure!(
                            path.is_file(),
                            "{} · {}",
                            UiLanguage::label(cx, "SDK unavailable"),
                            path.display()
                        );
                    }
                }
                anyhow::Ok(Some(action))
            })
        }
        .await;
        match result {
            Ok(choice) => choice,
            Err(error) => {
                workspace.update(cx, |workspace, cx| workspace.show_error(error, cx));
                None
            }
        }
    })
}

struct Chooser {
    focus: FocusHandle,
    profiles: Vec<Profile>,
    symbol: String,
    file: String,
    sdk: String,
    index: usize,
    sender: Option<oneshot::Sender<CodeActionsItem>>,
}
impl Focusable for Chooser {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl EventEmitter<DismissEvent> for Chooser {}
impl ModalView for Chooser {}
impl Chooser {
    fn select(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.profiles.is_empty() {
            self.index =
                (self.index as isize + delta).rem_euclid(self.profiles.len() as isize) as usize;
            cx.notify();
        }
    }
    fn launch(&mut self, cx: &mut Context<Self>) {
        if let Some(profile) = self.profiles.get(self.index)
            && let Some(sender) = self.sender.take()
        {
            if sender.send(profile.action.clone()).is_err() {
                log::warn!("Run menu closed before launch");
            }
        }
        cx.emit(DismissEvent);
    }
}
impl Render for Chooser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = UiLanguage::current(cx);
        let colors = cx.theme().colors().clone();
        let size = window.viewport_size();
        let detail = |label: &'static str, value: String| {
            h_flex()
                .gap_3()
                .child(
                    div()
                        .w(px(144.))
                        .flex_none()
                        .child(Label::new(lang.translate(label)).color(Color::Muted)),
                )
                .child(
                    div()
                        .id(label)
                        .min_w_0()
                        .tooltip(Tooltip::text(value.clone()))
                        .child(Label::new(value).truncate()),
                )
        };
        v_flex()
            .track_focus(&self.focus)
            .key_context("FerronCodeRun")
            .w(size.width.min(px(720.)) * 0.92)
            .elevation_3(cx)
            .overflow_hidden()
            .bg(colors.panel_background)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.launch(cx)))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select(-1, cx)))
            .child(
                h_flex()
                    .px_4()
                    .h(px(46.))
                    .gap_3()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(Label::new(lang.translate("Run from Code")).weight(FontWeight::SEMIBOLD))
                    .child(
                        Label::new(self.symbol.clone())
                            .color(Color::Accent)
                            .truncate(),
                    )
                    .child(div().flex_1())
                    .child(
                        Label::new(self.file.clone())
                            .color(Color::Muted)
                            .size(LabelSize::Small)
                            .truncate(),
                    )
                    .child(
                        IconButton::new("dismiss-run", IconName::Close)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(
                v_flex()
                    .id("code-profiles")
                    .max_h(size.height * 0.36)
                    .overflow_y_scroll()
                    .p_2()
                    .bg(colors.editor_background)
                    .children(self.profiles.iter().enumerate().map(|(index, profile)| {
                        let debug = profile.mode == "Debug";
                        h_flex()
                            .id(("code-profile", index))
                            .cursor_pointer()
                            .rounded_sm()
                            .h(px(34.))
                            .flex_none()
                            .gap_2()
                            .px_2()
                            .when(index == self.index, |row| row.bg(colors.element_selected))
                            .when(index != self.index, |row| {
                                row.hover(|row| row.bg(colors.element_hover))
                            })
                            .child(
                                Icon::new(if debug {
                                    IconName::Debug
                                } else {
                                    IconName::PlayFilled
                                })
                                .size(IconSize::Small)
                                .color(Color::Success),
                            )
                            .child(div().w(px(90.)).flex_none().child(
                                Label::new(lang.translate(profile.mode)).weight(FontWeight::MEDIUM),
                            ))
                            .child(Label::new(profile.action.label()).truncate())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.index = index;
                                cx.notify();
                            }))
                    })),
            )
            .when_some(self.profiles.get(self.index), |panel, profile| {
                panel
                    .child(
                        v_flex()
                            .p_4()
                            .gap_2()
                            .border_y_1()
                            .border_color(colors.border_variant)
                            .child(detail(
                                if profile.mode == "Debug" {
                                    "Adapter"
                                } else {
                                    "Profile"
                                },
                                profile.tool.clone(),
                            ))
                            .child(detail(
                                "Working directory",
                                profile.cwd.display().to_string(),
                            ))
                            .child(detail("SDK", self.sdk.clone())),
                    )
                    .child(
                        h_flex()
                            .h(px(52.))
                            .px_4()
                            .gap_2()
                            .justify_end()
                            .child(
                                Button::new("cancel-code", lang.translate("Cancel"))
                                    .width(px(90.))
                                    .style(ButtonStyle::Outlined)
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                            )
                            .child(
                                Button::new("launch-code", lang.translate(profile.mode))
                                    .width(px(112.))
                                    .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                                    .on_click(cx.listener(|this, _, _, cx| this.launch(cx))),
                            ),
                    )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::TaskSourceKind;
    use task::TaskTemplate;

    #[test]
    fn class_test_keeps_explicit_environment_and_directory() -> Result<()> {
        let context = TaskContext::default();
        let task = TaskTemplate {
            command: "python3".into(),
            label: "PriceTest".into(),
            tags: vec!["java-test-class".into()],
            cwd: Some("app".into()),
            env: collections::HashMap::from_iter([("JAVA_HOME".into(), "explicit".into())]),
            ..Default::default()
        }
        .resolve_task("class", &context)
        .context("resolve test")?;
        let root = std::env::temp_dir();
        let mut entry = profile(
            CodeActionsItem::Task(TaskSourceKind::UserInput, task),
            &context,
            &root,
        )
        .context("test profile")?;
        assert_eq!(entry.mode, "Test");
        assert_eq!(entry.cwd, root.join("app"));
        apply_sdk(&mut entry, Kind::Java, &root.join("sdk/bin/java"), &context)?;
        let CodeActionsItem::Task(_, task) = entry.action else {
            anyhow::bail!("expected a task")
        };
        assert_eq!(
            task.resolved.env.get("JAVA_HOME").map(String::as_str),
            Some("explicit")
        );
        Ok(())
    }

    #[test]
    fn debug_uses_resolved_directory_and_preserves_runtime_override() -> Result<()> {
        let mut context = TaskContext::default();
        let root = std::env::temp_dir();
        context.task_variables.insert(
            VariableName::WorktreeRoot,
            root.to_string_lossy().to_string(),
        );
        let scenario = serde_json::from_value(serde_json::json!({
            "adapter":"JavaScript","label":"server","request":"launch",
            "cwd":"$ZED_WORKTREE_ROOT/api","runtimeExecutable":"custom-node"
        }))?;
        let mut entry = profile(CodeActionsItem::DebugScenario(scenario), &context, &root)
            .context("debug profile")?;
        assert_eq!(entry.mode, "Debug");
        assert_eq!(entry.cwd, root.join("api"));
        apply_sdk(
            &mut entry,
            Kind::Node,
            &root.join("node/bin/node"),
            &context,
        )?;
        let CodeActionsItem::DebugScenario(scenario) = entry.action else {
            anyhow::bail!("expected debug scenario")
        };
        assert_eq!(
            scenario
                .config
                .get("runtimeExecutable")
                .and_then(|v| v.as_str()),
            Some("custom-node")
        );
        Ok(())
    }
}
