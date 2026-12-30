use crate::dock::PanelButtons;
use gpui::{App, Entity};
use ui::{IconButton, Tooltip, prelude::*};

gpui::actions!(
    ferron,
    [
        SearchEverywhere,
        NewProject,
        ProjectStructure,
        PreviewFormat,
        ReloadProject,
        BuildProject,
        ToggleBuild,
        RunProjectTests,
        SaveRunLayout,
        RestoreRunLayout,
        SaveDebugLayout,
        RestoreDebugLayout,
        SaveLayout,
        RestoreLayout,
        ResetLayout,
        ManagePackages
    ]
);

pub struct DependencyReportsChanged;
impl gpui::EventEmitter<DependencyReportsChanged> for crate::Workspace {}

pub struct DependencyReport {
    pub paths: Vec<std::sync::Arc<str>>,
    pub stale: bool,
}
pub type DependencyPaths =
    std::collections::BTreeMap<(std::path::PathBuf, &'static str), DependencyReport>;
pub struct DependencyHistory(pub fn(&crate::Workspace, &App) -> DependencyPaths);
impl gpui::Global for DependencyHistory {}

pub const SEARCH_EVERYWHERE: &str = "Search Everywhere";
pub const GO_TO_FILE: &str = "Go to File...";
pub const GO_TO_SYMBOL: &str = "Go to Symbol in Project";
pub const SPAWN_TASK: &str = "Spawn Task";
pub const START_DEBUGGER: &str = "Start Debugger";

pub(super) struct Studio {
    pub build_problems: Vec<Problem>,
    pub left: Entity<PanelButtons>,
    pub bottom: Entity<PanelButtons>,
    pub right: Entity<PanelButtons>,
}

pub fn command(
    name: &'static str,
    title: &'static str,
    icon: IconName,
    color: Color,
    cx: &App,
) -> Option<IconButton> {
    // Panels and task providers are registered by the application, outside workspace.
    let title = settings::UiLanguage::label(cx, title);
    let action = cx.build_action(name, None).ok()?;
    Some(
        IconButton::new(name, icon)
            .size(ButtonSize::Large)
            .icon_color(color)
            .aria_label(title)
            .tooltip(Tooltip::for_action_title(title, action.as_ref()))
            .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx)),
    )
}

pub struct RunControls(pub fn(&crate::Workspace, &mut App) -> gpui::AnyView);

impl gpui::Global for RunControls {}

pub fn toolbar(controls: Option<gpui::AnyView>, cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .gap_0p5()
        .when(ui::studio::enabled(cx), |bar| bar.gap_1().px_1())
        .children(controls)
        .children(command(
            "task::Rerun",
            "Rerun task",
            IconName::Rerun,
            Color::Default,
            cx,
        ))
        .children(command(
            "debugger::Stop",
            "Stop debugging",
            IconName::Stop,
            Color::Error,
            cx,
        ))
        .children(command(
            "ferron::SearchEverywhere",
            SEARCH_EVERYWHERE,
            IconName::MagnifyingGlass,
            Color::Default,
            cx,
        ))
}

impl Studio {
    pub(super) fn frame<T: IntoElement>(&self, content: T, cx: &App) -> impl IntoElement + use<T> {
        let colors = cx.theme().colors();
        let studio = ui::studio::enabled(cx);
        let rail = || {
            v_flex()
                .flex_none()
                .items_center()
                .w_10()
                .h_full()
                .py_1()
                .gap_1()
                .bg(if studio {
                    colors.background
                } else {
                    colors.panel_background
                })
                .border_color(if studio {
                    colors.background
                } else {
                    colors.border
                })
                .when(studio, |rail| rail.w(px(38.)).gap_2())
        };
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(studio, |frame| {
                frame.bg(colors.background).pt(px(4.)).pb(px(3.))
            })
            .child(
                rail()
                    .id("ferron-left")
                    .overflow_y_scroll()
                    .border_r_1()
                    .child(self.left.clone())
                    .child(div().flex_1())
                    .child(self.bottom.clone()),
            )
            .child(content)
            .child(
                rail()
                    .id("ferron-right")
                    .overflow_y_scroll()
                    .border_l_1()
                    .children(command(
                        "file_finder::Toggle",
                        GO_TO_FILE,
                        IconName::MagnifyingGlass,
                        Color::Default,
                        cx,
                    ))
                    .children(command(
                        "project_symbols::Toggle",
                        GO_TO_SYMBOL,
                        IconName::Code,
                        Color::Default,
                        cx,
                    ))
                    .child(self.right.clone()),
            )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FolderRole {
    Sources,
    Tests,
    Resources,
    Libraries,
    Excluded,
    Ordinary,
}

pub type Roles = std::collections::BTreeMap<String, FolderRole>;
#[derive(Default)]
pub struct FolderProfiles(
    std::cell::RefCell<std::collections::HashMap<std::path::PathBuf, std::sync::Arc<Roles>>>,
);
impl gpui::Global for FolderProfiles {}

impl FolderProfiles {
    pub fn key(root: &std::path::Path) -> anyhow::Result<String> {
        Ok(format!(
            "ferron.structure.v1:{}",
            root.to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid project path"))?
        ))
    }

    pub fn read(root: &std::path::Path, cx: &App) -> anyhow::Result<Roles> {
        db::kvp::KeyValueStore::global(cx)
            .read_kvp(&Self::key(root)?)?
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map(Option::unwrap_or_default)
            .map_err(Into::into)
    }

    pub fn cached(root: &std::path::Path, cx: &App) -> std::sync::Arc<Roles> {
        use util::ResultExt as _;
        let Some(cache) = cx.try_global::<Self>() else {
            return Default::default();
        };
        let mut profiles = cache.0.borrow_mut();
        if let Some(profile) = profiles.get(root) {
            return profile.clone();
        }
        let profile = std::sync::Arc::new(Self::read(root, cx).log_err().unwrap_or_default());
        profiles.insert(root.to_owned(), profile.clone());
        profile
    }
}

impl FolderRole {
    pub fn title(self) -> &'static str {
        match self {
            Self::Sources => "Source folder",
            Self::Tests => "Test folder",
            Self::Resources => "Resource folder",
            Self::Excluded => "Excluded folder",
            Self::Libraries => "Library folder",
            Self::Ordinary => "Ordinary folder",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProblemDiagnostic {
    pub provider: String,
    pub code: Option<String>,
    pub end: (u32, u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Problem {
    pub build: Option<BuildOrigin>,
    pub diagnostic: Option<ProblemDiagnostic>,
    pub source: &'static str,
    pub message: String,
    pub warning: bool,
    pub target: Option<(project::ProjectPath, u32, u32)>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct HubProblem {
    pub group: Option<(String, Option<String>)>,
    pub previous: std::sync::Arc<Vec<Problem>>,
    pub server: Option<usize>,
    pub server_name: Option<String>,
    pub original_warning: Option<bool>,
    pub merged_build: Option<Problem>,
    pub row: Problem,
    pub filter: &'static str,
    pub category: Option<(String, String, String)>,
    pub warnings: bool,
}

pub struct HubComparison {
    pub checkout_current: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    pub task: String,
    pub run: u32,
    pub root: std::path::PathBuf,
    pub problems: Vec<HubProblem>,
}
impl gpui::EventEmitter<HubComparison> for crate::Workspace {}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BuildOrigin {
    pub module: String,
    pub system: String,
    pub mode: String,
}

impl crate::Workspace {
    pub fn publish_build_problems(&mut self, problems: BuildProblems, cx: &mut Context<Self>) {
        self.studio.build_problems.clone_from(&problems.0);
        cx.emit(problems);
    }

    pub fn hub_problem_current(&self, problem: &HubProblem, cx: &App) -> bool {
        use language::Point;
        let row = &problem.row;
        let Some((path, line, column)) = row.target.as_ref() else {
            return false;
        };
        if row.build.is_some()
            && !self
                .studio
                .build_problems
                .contains(problem.merged_build.as_ref().unwrap_or(row))
        {
            return false;
        }
        let Some(server) = problem.server else {
            return row.diagnostic.is_none() && row.build.is_some();
        };
        let Some(detail) = row.diagnostic.as_ref() else {
            return false;
        };
        let project = self.project().read(cx);
        let Some(buffer) = project.get_open_buffer(path, cx) else {
            return false;
        };
        let snapshot = buffer.read(cx).snapshot();
        let matches = |snapshot: &language::BufferSnapshot, warning: bool| {
            snapshot
                .diagnostic_entries_in_range_with_server_id(
                    Point::zero()..snapshot.max_point(),
                    false,
                )
                .any(|(id, raw)| {
                    if id.0 != server {
                        return false;
                    }
                    let entry: language::DiagnosticEntryRef<'_, Point> = raw.resolve(&snapshot);
                    let diagnostic = entry.diagnostic;
                    diagnostic.is_primary
                        && diagnostic.severity <= lsp::DiagnosticSeverity::WARNING
                        && warning == (diagnostic.severity == lsp::DiagnosticSeverity::WARNING)
                        && entry.range.start == Point::new(*line, *column)
                        && (entry.range.end.row, entry.range.end.column) == detail.end
                        && diagnostic.source.as_deref().unwrap_or("LSP") == detail.provider
                        && diagnostic.code.as_ref().map(ToString::to_string) == detail.code
                        && diagnostic.message.to_string() == row.message
                })
        };
        matches(&snapshot, problem.original_warning.unwrap_or(row.warning))
            && matches(&snapshot.for_diagnostic_display(cx), row.warning)
    }
}

pub struct BuildProblems(
    pub Vec<Problem>,
    pub Option<(project::WorktreeId, BuildOrigin)>,
);
impl gpui::EventEmitter<BuildProblems> for crate::Workspace {}

// GPUI clips children to rectangular bounds, including the editor canvas.
pub(super) fn corners(cx: &App) -> impl IntoElement + use<> {
    let background = cx.theme().colors().background;
    div()
        .absolute()
        .inset_0()
        .children((0..4).map(move |index| {
            gpui::svg()
                .path("icons/ferron_corner.svg")
                .absolute()
                .size(px(9.))
                .text_color(background)
                .when(index < 2, |el| el.top_0())
                .when(index >= 2, |el| el.bottom_0())
                .when(index == 1 || index == 2, |el| el.right_0())
                .when(index == 0 || index == 3, |el| el.left_0())
                .with_transformation(gpui::Transformation::rotate(gpui::radians(
                    index as f32 * std::f32::consts::FRAC_PI_2,
                )))
        }))
}

pub(super) fn path_bar(
    pane: &Entity<crate::Pane>,
    window: &Window,
    cx: &App,
) -> Option<gpui::AnyElement> {
    if !ui::studio::enabled(cx) {
        return None;
    }
    let pane = pane.read(cx);
    let item = pane.active_item()?;
    let path = item.project_path(cx)?;
    let owner = pane.workspace.upgrade()?;
    let project = owner.read(cx).project().clone();
    let tree = project.read(cx).worktree_for_id(path.worktree_id, cx)?;
    let tree = tree.read(cx);
    let full = path.path.as_unix_str();
    let mut segments = Vec::new();
    let mut current = Some(path.path.as_ref());
    while let Some(part) = current {
        if let Some(entry) = tree.entry_for_path(part) {
            let name = if part.as_unix_str().is_empty() {
                tree.root_name_str()
            } else {
                part.as_unix_str().rsplit('/').next()?
            };
            segments.push((name.to_owned(), entry.id));
        }
        current = part.parent();
    }
    if segments.is_empty() {
        return None;
    }
    let count = segments.len();
    let mut bar = h_flex()
        .min_w_0()
        .overflow_hidden()
        .gap_px()
        .id("studio-path-bar");
    let compact = window.viewport_size().width < px(1000.);
    let visible_tail = if compact { 2 } else { 3 };
    let hidden = segments
        .iter()
        .skip(visible_tail)
        .rev()
        .skip(1)
        .cloned()
        .collect::<Vec<_>>();
    let mut hidden = Some(hidden);
    for (index, (name, id)) in segments.into_iter().enumerate().rev() {
        if index >= visible_tail && index + 1 < count {
            if let Some(folders) = hidden.take() {
                let project = project.clone();
                bar = bar.child(
                    ui::PopoverMenu::new("studio-path-folders")
                        .trigger(Button::new("studio-path-more", "…").color(Color::Muted))
                        .anchor(gpui::Anchor::BottomLeft)
                        .menu(move |window, cx| {
                            Some(ui::ContextMenu::build(window, cx, |mut menu, _, _| {
                                for (name, id) in &folders {
                                    let project = project.clone();
                                    let id = *id;
                                    menu = menu.entry(name.clone(), None, move |_, cx| {
                                        project.update(cx, |_, cx| {
                                            cx.emit(project::Event::RevealInProjectPanel(id))
                                        })
                                    });
                                }
                                menu
                            }))
                        }),
                );
            }
            continue;
        }
        let project = project.clone();
        let short = if index == 0 {
            util::truncate_and_remove_front(&name, if compact { 26 } else { 36 })
        } else {
            util::truncate_and_trailoff(&name, if compact { 12 } else { 18 })
        };
        bar = bar
            .when(index + 1 < count, |bar| {
                bar.child(
                    Icon::new(IconName::ChevronRight)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .child(
                Button::new(("studio-path", index), short)
                    .when(index == 0, |button| {
                        button.start_icon(
                            item.tab_icon(window, cx)
                                .map(|icon| icon.size(IconSize::Small)),
                        )
                    })
                    .label_size(LabelSize::Small)
                    .color(if index == 0 {
                        Color::Default
                    } else {
                        Color::Muted
                    })
                    .tooltip(Tooltip::text(if index == 0 {
                        full.to_owned()
                    } else {
                        name
                    }))
                    .on_click(move |_, _, cx| {
                        project.update(cx, |_, cx| {
                            cx.emit(project::Event::RevealInProjectPanel(id))
                        })
                    }),
            );
    }
    Some(bar.into_any_element())
}

pub fn project_badge(name: Option<&str>, window: &Window, cx: &App) -> Option<gpui::AnyElement> {
    if !ui::studio::enabled(cx) || window.viewport_size().width < px(1000.) {
        return None;
    }
    let initials = name?
        .split(['-', '_', ' '])
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    if initials.is_empty() {
        return None;
    }
    Some(
        h_flex()
            .ml_2()
            .px_1()
            .min_w(px(20.))
            .h(px(20.))
            .justify_center()
            .rounded(px(4.))
            .bg(cx.theme().colors().element_selected)
            .child(
                Label::new(initials)
                    .size(LabelSize::Small)
                    .color(Color::Accent),
            )
            .into_any_element(),
    )
}

#[derive(Clone, PartialEq, gpui::Action)]
#[action(no_json, no_register)]
pub enum HubSources {
    Git {
        root: std::path::PathBuf,
        request: GitRequest,
    },
    Failure {
        problems: Vec<(Problem, String)>,
        entry: usize,
        tree: project::WorktreeId,
        root: std::path::PathBuf,
        system: String,
        module: String,
        tests: Vec<(usize, String)>,
        command: String,
        exit_code: Option<i32>,
        output: String,
        truncated: bool,
    },
    Files(Vec<project::ProjectPath>),
    Problems(Vec<HubProblem>),
}

#[derive(Clone, PartialEq)]
pub enum GitRequest {
    Review {
        staged: bool,
        paths: Vec<String>,
    },
    Message,
    Explain(String),
    Branch(String),
    Conflicts,
    History {
        commit: String,
        path: String,
        current_path: String,
    },
}

impl GitRequest {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Review { staged: true, .. } => "Hub: Review staged",
            Self::Review { staged: false, .. } => "Hub: Review unstaged",
            Self::Message => "Hub: Suggest message",
            Self::Explain(_) => "Hub: Explain commit",
            Self::Branch(_) => "Hub: Review branch",
            Self::Conflicts => "Hub: Suggest resolutions",
            Self::History { .. } => "Hub: Investigate file history",
        }
    }
}

pub fn hub_enabled(cx: &App) -> bool {
    use settings::Settings;
    !project::DisableAiSettings::get_global(cx).disable_ai
        && cx
            .global::<settings::SettingsStore>()
            .merged_settings()
            .agent_hub
            .as_ref()
            .is_some_and(|settings| settings.enabled == Some(true))
}

#[derive(Clone, PartialEq, gpui::Action)]
#[action(no_json, no_register)]
pub struct RepeatHubTests {
    pub tests: Vec<(usize, String)>,
    pub branch: Option<String>,
    pub checkout: std::path::PathBuf,
    pub entry: usize,
    pub tree: project::WorktreeId,
    pub directory: std::path::PathBuf,
}

pub fn private_hub_path(line: &str) -> bool {
    line.contains(['\\', '~'])
        || line.contains("://")
        || line
            .split(|character: char| {
                character.is_whitespace() || "`=<>:()[],@;|{}'\"".contains(character)
            })
            .any(|word| {
                word.starts_with('/')
                    || (word.starts_with('-')
                        && word.contains('/')
                        && !["-isystem", "-iquote", "-include", "-I", "-L", "-o"]
                            .iter()
                            .any(|flag| {
                                word.strip_prefix(flag).is_some_and(|path| {
                                    !path.starts_with('/') && !path.is_empty() && path.contains('/')
                                })
                            }))
                    || word.split('/').any(|part| {
                        part == ".."
                            || part.starts_with(".env")
                            || part.starts_with(".ssh")
                            || part.ends_with(".pem")
                            || part.ends_with(".key")
                            || part == "id_rsa"
                    })
            })
}

pub fn clean_hub_message(message: &str) -> String {
    message.split_inclusive('\n').map(clean_hub_line).collect()
}

fn clean_hub_line(message: &str) -> String {
    let mut quote = None;
    let mut previous = None;
    let mut cleaned = String::new();
    for part in message.split_inclusive(|character: char| {
        if quote == Some(character) {
            quote = None;
        } else if quote.is_none()
            && (matches!(character, '"' | '`')
                || (character == '\'' && !previous.is_some_and(char::is_alphanumeric)))
        {
            quote = Some(character);
        }
        previous = Some(character);
        quote.is_none() && character.is_whitespace()
    }) {
        if private_hub_path(part) {
            cleaned.push_str("[••••]");
            // A compiler may print an unquoted path containing arbitrary spaces.
            let token = part.trim_end();
            if !['"', '\'', '`'].iter().any(|quote| {
                token
                    .strip_prefix(*quote)
                    .is_some_and(|rest| rest.ends_with(*quote))
            }) {
                if message.ends_with('\n') {
                    cleaned.push('\n');
                }
                break;
            }
            cleaned.push_str(&part[token.len()..]);
        } else {
            cleaned.push_str(part);
        }
    }
    cleaned
}

#[derive(Clone, Debug)]
pub struct HubObservation {
    pub task: String,
    pub repository: String,
    pub backend: String,
    pub worktree: std::path::PathBuf,
    pub observed_ms: u64,
}

impl HubObservation {
    pub fn backend_label(backend: &str, language: settings::UiLanguage) -> &str {
        match backend {
            "unknown" | "" => language.translate("Unknown executor"),
            known => known,
        }
    }

    pub fn age(&self, now_ms: u64) -> Option<u64> {
        now_ms
            .checked_sub(self.observed_ms)
            .filter(|age| *age < 15_000)
    }
}

#[derive(Default)]
pub struct HubPaths {
    pub roots: Vec<std::path::PathBuf>,
    pub changes: std::collections::HashMap<std::path::PathBuf, Vec<HubObservation>>,
}
impl HubPaths {
    pub fn next_expiry(&self, now: u64) -> Option<u64> {
        self.changes
            .values()
            .flatten()
            .map(|change| {
                change
                    .observed_ms
                    .saturating_add(15_000)
                    .saturating_sub(now)
            })
            .min()
    }
}

#[derive(Default)]
pub struct HubIndicators(pub std::collections::HashMap<gpui::EntityId, HubPaths>);
impl gpui::Global for HubIndicators {}

impl HubIndicators {
    pub fn now_ms() -> Option<u64> {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        // Leave room for observations already up to one TTL old on the first poll.
        let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
        u64::try_from(elapsed.as_millis()).ok()?.checked_add(15_000)
    }

    pub fn replace(owner: gpui::EntityId, paths: Option<HubPaths>, cx: &mut App) {
        if paths.is_none()
            && !cx
                .try_global::<Self>()
                .is_some_and(|store| store.0.contains_key(&owner))
        {
            return;
        }
        cx.update_default_global::<Self, _>(|store, _| {
            if let Some(paths) = paths {
                store.0.insert(owner, paths);
            } else {
                store.0.remove(&owner);
            }
        });
    }
}
#[test]
fn hub_observations_expire_from_the_observation_time() {
    let change = HubObservation {
        task: "7".into(),
        repository: "child".into(),
        backend: "local".into(),
        worktree: "/temporary".into(),
        observed_ms: 2000,
    };
    assert_eq!(
        HubObservation::backend_label("unknown", settings::UiLanguage::English),
        "Unknown executor"
    );
    assert_eq!(
        HubObservation::backend_label("qwen", settings::UiLanguage::English),
        "qwen"
    );
    assert_eq!(change.age(1999), None);
    assert_eq!(change.age(2000), Some(0));
    assert_eq!(change.age(16999), Some(14999));
    assert_eq!(change.age(17000), None);
}
