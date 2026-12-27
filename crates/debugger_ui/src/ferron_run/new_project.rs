use super::{
    sdk::{self, Kind, Operation},
    templates,
};
use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PathPromptOptions};
use serde_json::{Value, json};
use settings::UiLanguage;
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use ui::{Checkbox, ContextMenu, DropdownMenu, ListItem, TintColor, prelude::*};
use ui_input::InputField;
use util::{ResultExt as _, command::new_command};
use workspace::{DismissDecision, ModalView, OpenMode, OpenOptions, Workspace, WorkspaceMatching};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectType {
    Python,
    Rust,
    Go,
    Java,
    Kotlin,
    JavaScript,
    TypeScript,
    Empty,
}
const TYPES: [ProjectType; 8] = [
    ProjectType::Python,
    ProjectType::Rust,
    ProjectType::Go,
    ProjectType::Java,
    ProjectType::Kotlin,
    ProjectType::JavaScript,
    ProjectType::TypeScript,
    ProjectType::Empty,
];

impl ProjectType {
    fn title(self) -> &'static str {
        match self {
            Self::Python => "Python",
            Self::Rust => "Rust",
            Self::Go => "Go",
            Self::Java => "Java",
            Self::Kotlin => "Kotlin",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Empty => "Empty project",
        }
    }
    fn kind(self) -> Option<Kind> {
        match self {
            Self::Python => Some(Kind::Python),
            Self::Rust => Some(Kind::Rust),
            Self::Go => Some(Kind::Go),
            Self::Java | Self::Kotlin => Some(Kind::Java),
            Self::JavaScript | Self::TypeScript => Some(Kind::Node),
            Self::Empty => None,
        }
    }
    fn systems(self) -> &'static [&'static str] {
        match self {
            Self::Python => &["venv", "uv", "Poetry", "Conda"],
            Self::Rust => &["Cargo"],
            Self::Go => &["Go Modules"],
            Self::Java => &["Maven", "Gradle"],
            Self::Kotlin => &["Gradle"],
            Self::JavaScript | Self::TypeScript => &["npm", "pnpm", "yarn"],
            Self::Empty => &[],
        }
    }
    fn source(self) -> &'static str {
        match self {
            Self::Python => "main.py",
            Self::Rust => "src/main.rs",
            Self::Go => "main.go",
            Self::Java => "src/main/java/Main.java",
            Self::Kotlin => "src/main/kotlin/Main.kt",
            Self::JavaScript => "src/index.js",
            Self::TypeScript => "src/index.ts",
            Self::Empty => "README.md",
        }
    }
}

struct Plan {
    language: ProjectType,
    system: &'static str,
    parent: PathBuf,
    name: String,
    sdk: PathBuf,
    git: bool,
    configurations: bool,
}

pub(super) fn tool(name: &str, bin: Option<&Path>) -> Result<PathBuf> {
    let paths = env::var_os("PATH").unwrap_or_default();
    for dir in bin
        .map(Path::to_path_buf)
        .into_iter()
        .chain(env::split_paths(&paths))
        .filter(|dir| dir.is_absolute())
    {
        for suffix in if cfg!(windows) {
            &[".exe", ".cmd", ".bat"][..]
        } else {
            &[""][..]
        } {
            let path = dir.join(format!("{name}{suffix}"));
            if path.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if path.metadata()?.permissions().mode() & 0o111 == 0 {
                        continue;
                    }
                }
                return Ok(path);
            }
        }
    }
    anyhow::bail!("Tool not found: {name}")
}

fn write(root: &Path, relative: &str, content: &str) -> Result<()> {
    let file = root.join(relative);
    fs::create_dir_all(file.parent().context("Missing parent")?)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)?
        .write_all(content.as_bytes())?;
    Ok(())
}

impl Plan {
    fn destination(&self) -> Result<PathBuf> {
        let name = &self.name;
        ensure!(
            !name.trim().is_empty()
                && name.trim() == name
                && !name.starts_with('.')
                && !name.ends_with('.')
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ')),
            "Invalid project name"
        );
        ensure!(
            self.parent.is_absolute() && self.parent.is_dir(),
            "Choose an existing parent directory"
        );
        let root = self.parent.canonicalize()?.join(name);
        ensure!(
            !root.try_exists()? && !root.is_symlink(),
            "Directory already exists"
        );
        Ok(root)
    }

    async fn check(&self) -> Result<(PathBuf, Option<PathBuf>, String)> {
        let root = self.destination()?;
        if self.git {
            tool("git", None)?;
        }
        let Some(kind) = self.language.kind() else {
            return Ok((root, None, String::new()));
        };
        ensure!(
            self.language.systems().contains(&self.system),
            "Unknown build system"
        );
        if self.system == "Conda" {
            tool("conda", None)?;
            return Ok((root, None, "Conda".into()));
        }
        ensure!(self.sdk.is_absolute(), "Select a local SDK first");
        let (sdk, version) =
            sdk::inspect(&self.parent, kind, self.sdk.clone(), Operation::Check).await?;
        if kind == Kind::Java {
            let major = version
                .split(|c: char| !c.is_ascii_digit())
                .find(|part| !part.is_empty())
                .and_then(|part| part.parse::<u32>().ok());
            ensure!(
                major.is_some_and(|number| number >= 17),
                "JDK 17 or newer required"
            );
        }
        if self.language == ProjectType::TypeScript {
            let mut numbers = version
                .trim_start_matches('v')
                .split('.')
                .filter_map(|s| s.parse::<u32>().ok());
            let major = numbers.next().unwrap_or_default();
            let minor = numbers.next().unwrap_or_default();
            ensure!(
                major >= 24 || major == 23 && minor >= 6 || major == 22 && minor >= 18,
                "TypeScript requires Node.js 22.18+ or 24+"
            );
        }
        let required = match self.system {
            "Maven" => Some("mvn"),
            "Gradle" => Some("gradle"),
            "Poetry" => Some("poetry"),

            "uv" | "npm" | "pnpm" | "yarn" => Some(self.system),
            _ => None,
        };
        if let Some(name) = required {
            tool(
                name,
                if kind == Kind::Node {
                    sdk.parent()
                } else {
                    None
                },
            )?;
        }
        Ok((root, Some(sdk), version))
    }

    fn scaffold(&self, root: &Path) -> Result<()> {
        use ProjectType::*;
        let id = self.name.to_ascii_lowercase();
        let id = if id.starts_with(|c: char| c.is_ascii_alphabetic())
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !id.ends_with('-')
            && !matches!(
                id.as_str(),
                "test" | "build" | "deps" | "examples" | "incremental"
            ) {
            id.as_str()
        } else {
            "app"
        };
        write(root, "README.md", &format!("# {}\n", self.name))?;
        let source = match self.language {
            Empty => return Ok(()),
            Python => {
                write(
                    root,
                    "pyproject.toml",
                    &format!("[project]\nname = \"{id}\"\nversion = \"0.1.0\"\n"),
                )?;
                "def main():\n    print(\"Hello, world!\")\n\n\nif __name__ == \"__main__\":\n    main()\n"
            }
            Rust => {
                write(
                    root,
                    "Cargo.toml",
                    &format!(
                        "[package]\nname = \"{id}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
                    ),
                )?;
                "fn main() {\n    println!(\"Hello, world!\");\n}\n"
            }
            Go => {
                write(
                    root,
                    "go.mod",
                    &format!("module example.com/{id}\n\ngo 1.21\n"),
                )?;
                "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(\"Hello, world!\")\n}\n"
            }
            Java | Kotlin => {
                if self.system == "Maven" {
                    write(
                        root,
                        "pom.xml",
                        &format!(
                            r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>{id}</artifactId>
  <version>1.0-SNAPSHOT</version>
  <properties>
    <maven.compiler.source>17</maven.compiler.source>
    <maven.compiler.target>17</maven.compiler.target>
    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>
  </properties>
</project>
"#
                        ),
                    )?;
                } else {
                    write(
                        root,
                        "settings.gradle.kts",
                        &format!(
                            "pluginManagement {{ repositories {{ mavenCentral(); gradlePluginPortal() }} }}\nrootProject.name = \"{id}\"\n"
                        ),
                    )?;
                    let (plugin, class) = if self.language == Kotlin {
                        ("kotlin(\"jvm\") version \"2.3.20\"", "MainKt")
                    } else {
                        ("java", "Main")
                    };
                    write(
                        root,
                        "build.gradle.kts",
                        &format!(
                            "plugins {{\n    {plugin}\n    application\n}}\n\nrepositories {{ mavenCentral() }}\napplication {{ mainClass.set(\"{class}\") }}\n"
                        ),
                    )?;
                }
                if self.language == Kotlin {
                    "fun main() {\n    println(\"Hello, world!\")\n}\n"
                } else {
                    "public class Main {\n    public static void main(String[] args) {\n        System.out.println(\"Hello, world!\");\n    }\n}\n"
                }
            }
            JavaScript | TypeScript => {
                let package = json!({"name":id,"private":true,"type":"module","scripts":{"start":format!("node {}",self.language.source())}});
                write(
                    root,
                    "package.json",
                    &format!("{}\n", serde_json::to_string_pretty(&package)?),
                )?;
                if self.language == TypeScript {
                    write(
                        root,
                        "tsconfig.json",
                        "{\n  \"compilerOptions\": { \"strict\": true, \"noEmit\": true, \"target\": \"ESNext\", \"module\": \"NodeNext\" }\n}\n",
                    )?;
                    "const message: string = 'Hello, world!';\nconsole.log(message);\n"
                } else {
                    "console.log('Hello, world!');\n"
                }
            }
        };
        write(root, self.language.source(), source)?;
        if self.configurations {
            self.write_configs(root)?;
        }
        Ok(())
    }

    fn write_configs(&self, root: &Path) -> Result<()> {
        use ProjectType::*;
        let (run, debug) = match self.language {
            Python => ("Python · Script", "Python · Script"),
            Rust => ("Cargo · Run", "Rust · Cargo"),
            Go => ("Go · Run", "Go · Delve"),
            Java if self.system == "Maven" => ("Java · Application", "Java · Application"),
            Java => ("Gradle · Java / Kotlin", "Java · Application"),
            Kotlin => ("Gradle · Java / Kotlin", "Kotlin · JVM attach"),
            JavaScript | TypeScript => ("npm · Dev", "Node.js · Script"),
            Empty => return Ok(()),
        };
        let lookup = |debug, name| -> Result<Value> {
            Ok(templates::catalog(debug, &[], cfg!(windows))
                .into_iter()
                .find(|item| item.name == name)
                .context("Missing launch template")?
                .value)
        };
        let mut task = lookup(false, run)?;
        let mut scenario = lookup(true, debug)?;
        let source = self.language.source();
        match self.language {
            Python => {
                let python = if cfg!(windows) {
                    if self.system == "Conda" {
                        ".venv/python.exe"
                    } else {
                        ".venv/Scripts/python.exe"
                    }
                } else {
                    ".venv/bin/python"
                };
                task["command"] = json!(python);
                task["args"] = json!([source]);
                scenario["python"] = json!(format!("$ZED_WORKTREE_ROOT/{python}"));
                scenario["program"] = json!(format!("$ZED_WORKTREE_ROOT/{source}"));
            }
            Java => {
                if self.system == "Maven" {
                    task["args"] = json!([source]);
                }
                scenario["build"] = if self.system == "Maven" {
                    json!({"command":"mvn","args":["compile"]})
                } else {
                    json!({"command":"gradle","args":["classes"]})
                };
            }
            JavaScript | TypeScript => {
                task["label"] = json!(format!("{} · Start", self.system));
                task["command"] = json!(self.system);
                task["args"] = json!(["run", "start"]);
                scenario["program"] = json!(format!("$ZED_WORKTREE_ROOT/{source}"));
            }
            _ => {}
        }
        let mut tasks = vec![task];
        if self.language == Kotlin {
            tasks.push(json!({"label":"Gradle · Debug JVM","command":"gradle","args":["run","--debug-jvm"],"cwd":"$ZED_WORKTREE_ROOT"}));
        }
        if self.system == "Maven" {
            tasks.push(lookup(false, "Maven · Package")?);
        }
        for value in &tasks {
            serde_json::from_value::<task::TaskTemplate>(value.clone())?;
        }
        serde_json::from_value::<task::DebugScenario>(scenario.clone())?;
        write(
            root,
            ".zed/tasks.json",
            &format!("{}\n", serde_json::to_string_pretty(&tasks)?),
        )?;
        write(
            root,
            ".zed/debug.json",
            &format!("{}\n", serde_json::to_string_pretty(&[scenario])?),
        )
    }

    async fn create(&self, root: &Path) -> Result<()> {
        fs::create_dir(root)?;
        self.scaffold(root)?;
        if self.git {
            write(
                root,
                ".gitignore",
                ".venv/\n__pycache__/\n*.pyc\nnode_modules/\ntarget/\n.gradle/\nbuild/\n.env\n",
            )?;
            let mut git = new_command(tool("git", None)?);
            git.args(["init", "--quiet"])
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR");
            sdk::execute(git, root).await?;
        }
        if self.language == ProjectType::Python {
            sdk::inspect(
                root,
                Kind::Python,
                self.sdk.clone(),
                Operation::Create(self.system),
            )
            .await?;
        }
        Ok(())
    }
}

struct Wizard {
    app_state: std::sync::Arc<workspace::AppState>,
    focus: FocusHandle,
    name: Entity<InputField>,
    parent: Entity<InputField>,
    sdk: Entity<InputField>,
    candidates: Vec<PathBuf>,
    language: ProjectType,
    system: &'static str,
    git: bool,
    configurations: bool,
    busy: bool,
    status: Result<String, String>,
}

pub(super) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &workspace::ferron::NewProject, window, cx| {
            let app_state = workspace.app_state().clone();
            workspace.toggle_modal(window, cx, move |window, cx| {
                let language = UiLanguage::current(cx);
                let name = cx.new(|cx| {
                    InputField::new(window, cx, "my-project")
                        .label(language.translate("Project name"))
                        .tab_stop(true)
                        .tab_index(1)
                });
                let parent = cx.new(|cx| {
                    InputField::new(window, cx, "…")
                        .label(language.translate("Parent directory"))
                        .tab_stop(true)
                        .tab_index(2)
                });
                if let Some(home) = env::home_dir() {
                    parent.update(cx, |field, cx| {
                        field.set_text(&home.to_string_lossy(), window, cx)
                    });
                }
                let sdk = cx.new(|cx| {
                    InputField::new(window, cx, "…")
                        .label(language.translate("Executable or SDK directory"))
                        .tab_stop(true)
                        .tab_index(3)
                });
                let mut wizard = Wizard {
                    app_state,
                    focus: cx.focus_handle(),
                    name,
                    parent,
                    sdk,
                    candidates: vec![],
                    language: ProjectType::Python,
                    system: "venv",
                    git: false,
                    configurations: true,
                    busy: false,
                    status: Ok(String::new()),
                };
                wizard.select(ProjectType::Python, window, cx);
                wizard
            })
        });
    })
    .detach();
}

impl Wizard {
    fn select(&mut self, language: ProjectType, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.language = language;
        self.system = language.systems().first().copied().unwrap_or_default();
        self.status = Ok(String::new());
        self.candidates.clear();
        self.sdk.update(cx, |field, cx| field.clear(window, cx));
        cx.notify();
        let Some(kind) = language.kind() else {
            return;
        };
        let root = env::home_dir().unwrap_or_default();
        let scan = cx.background_spawn(async move { sdk::discover(&root, kind) });
        cx.spawn_in(window, async move |this, cx| {
            let found = scan.await;
            this.update_in(cx, |this, window, cx| {
                if this.language != language {
                    return;
                }
                if !this.busy
                    && this.sdk.read(cx).text(cx).is_empty()
                    && let Some(path) = found.first()
                {
                    this.sdk.update(cx, |field, cx| {
                        field.set_text(&path.to_string_lossy(), window, cx)
                    });
                }
                this.candidates = found;
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = prompt.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            this.parent.update(cx, |field, cx| {
                                field.set_text(&path.to_string_lossy(), window, cx)
                            });
                        }
                    }
                    Ok(Err(error)) => this.status = Err(error.to_string()),
                    _ => {}
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn submit(&mut self, create: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let plan = Plan {
            language: self.language,
            system: self.system,
            name: self.name.read(cx).text(cx),
            parent: self.parent.read(cx).text(cx).into(),
            sdk: self.sdk.read(cx).text(cx).into(),
            git: self.git,
            configurations: self.configurations,
        };
        let state = self.app_state.clone();
        let store = KeyValueStore::global(cx);
        let language = UiLanguage::current(cx);
        self.busy = true;
        self.status = Ok(language
            .translate(if create {
                "Creating project…"
            } else {
                "Working…"
            })
            .into());
        cx.notify();
        let timeout = cx.background_executor().timer(Duration::from_secs(30));
        let check = cx.background_spawn(async move {
            let result = plan.check().await?;
            anyhow::Ok((plan, result))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<String> = async {
                let (plan, (root, path, version)) =
                    match futures::future::select(check, timeout).await {
                        futures::future::Either::Left((result, _)) => result?,
                        _ => anyhow::bail!("Dependency check timed out"),
                    };
                if !create {
                    let ready = language.translate("Ready to create");
                    return Ok(if version.is_empty() {
                        ready.to_string()
                    } else {
                        format!("{ready} · {version}")
                    });
                }
                let kind = plan.language.kind();
                let source = root.join(plan.language.source());
                let folder = root.clone();
                let timeout = cx.background_executor().timer(Duration::from_secs(300));
                let job = cx.background_spawn(async move { plan.create(&folder).await });
                match futures::future::select(job, timeout).await {
                    futures::future::Either::Left((result, _)) => result.with_context(|| {
                        format!(
                            "{} · {}",
                            language.translate("Project creation failed"),
                            root.display()
                        )
                    })?,
                    _ => anyhow::bail!("SDK timeout"),
                }
                if let (Some(kind), Some(path)) = (kind, path)
                    && kind != Kind::Python
                {
                    store
                        .write_kvp(
                            kind.key(&root)?,
                            path.to_str().context("Invalid SDK path")?.to_owned(),
                        )
                        .await?;
                }
                cx.update(|_, cx| {
                    workspace::open_paths(
                        &[root, source],
                        state,
                        OpenOptions {
                            open_mode: OpenMode::NewWindow,
                            workspace_matching: WorkspaceMatching::None,
                            ..Default::default()
                        },
                        cx,
                    )
                })?
                .await?;
                Ok(String::new())
            }
            .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(_) if create => cx.emit(DismissEvent),
                    Ok(message) => this.status = Ok(message),
                    Err(error) => {
                        let message = format!("{error:#}");
                        this.status =
                            Err(if let Some((title, details)) = message.split_once(": ") {
                                format!("{}: {details}", language.translate(title))
                            } else {
                                language.translate(&message).into()
                            });
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
}

impl EventEmitter<DismissEvent> for Wizard {}
impl Focusable for Wizard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl ModalView for Wizard {
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        DismissDecision::Dismiss(!self.busy)
    }
}

impl Render for Wizard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let colors = cx.theme().colors().clone();
        let mut list = v_flex()
            .id("new-project-languages")
            .w(rems(12.))
            .h_full()
            .overflow_y_scroll()
            .p_2()
            .bg(colors.panel_background)
            .gap_1();
        for kind in TYPES {
            list = list.child(
                ListItem::new(kind.title())
                    .toggle_state(self.language == kind)
                    .child(Label::new(if kind == ProjectType::Empty {
                        language.translate(kind.title())
                    } else {
                        kind.title()
                    }))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select(kind, window, cx)),
                    ),
            );
        }
        let mut form = v_flex()
            .id("project-details")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(self.name.clone())
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(div().flex_1().min_w_0().child(self.parent.clone()))
                    .child(
                        Button::new("browse", language.translate("Browse…"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                    ),
            );
        if self.language != ProjectType::Empty {
            let systems = self.language.systems();
            let owner = cx.weak_entity();
            let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
                for &option in systems {
                    let owner = owner.clone();
                    menu = menu.entry(option, None, move |_, cx| {
                        owner
                            .update(cx, |this, cx| {
                                if !this.busy {
                                    this.system = option;
                                    this.status = Ok(String::new());
                                    cx.notify();
                                }
                            })
                            .log_err();
                    });
                }
                menu
            });
            let owner = cx.weak_entity();
            let paths = self.candidates.clone();
            let sdk_menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
                for path in paths {
                    let owner = owner.clone();
                    let text = path.display().to_string();
                    menu = menu.entry(text.clone(), None, move |window, cx| {
                        owner
                            .update(cx, |this, cx| {
                                if !this.busy {
                                    this.sdk
                                        .update(cx, |field, cx| field.set_text(&text, window, cx));
                                    this.status = Ok(String::new());
                                    cx.notify();
                                }
                            })
                            .log_err();
                    });
                }
                menu
            });
            form = form
                .child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(language.translate(
                            if self.language == ProjectType::Python {
                                "Python environment"
                            } else {
                                "Build system"
                            },
                        )))
                        .child(DropdownMenu::new("project-system", self.system, menu)),
                )
                .when(self.system != "Conda", |form| form.child(self.sdk.clone()))
                .when(
                    self.system != "Conda" && !self.candidates.is_empty(),
                    |form| {
                        form.child(h_flex().child(DropdownMenu::new(
                            "project-sdk",
                            language.translate("Select SDK"),
                            sdk_menu,
                        )))
                    },
                )
                .child(
                    Checkbox::new("launch-configs", self.configurations.into())
                        .label(language.translate("Create run and debug configurations"))
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.configurations = !this.configurations;
                            cx.notify();
                        })),
                );
        }
        form = form
            .child(
                Checkbox::new("git-init", self.git.into())
                    .label(language.translate("Initialize Git repository"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.git = !this.git;
                        cx.notify();
                    })),
            )
            .child(Label::new(self.language.source()).color(Color::Muted));
        let size = window.viewport_size();
        v_flex()
            .track_focus(&self.focus)
            .key_context("NewProject")
            .w(size.width.min(px(880.)) * 0.95)
            .h(size.height.min(px(680.)) * 0.9)
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                if !this.busy {
                    cx.emit(DismissEvent)
                }
            }))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                h_flex()
                    .p_3()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(Label::new(language.translate("New local project"))),
            )
            .child(h_flex().min_h_0().flex_1().child(list).child(form))
            .child(div().px_3().py_1().child(match &self.status {
                Ok(message) => Label::new(message.clone()).color(Color::Muted),
                Err(message) => Label::new(message.clone()).color(Color::Error),
            }))
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .child(
                        Button::new("check", language.translate("Check dependencies"))
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit(false, window, cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel", language.translate("Cancel"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("create", language.translate("Create project"))
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit(true, window, cx)),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_templates() -> Result<()> {
        let parent = env::temp_dir().join(format!("ferron-project-{}", std::process::id()));
        fs::create_dir(&parent)?;
        let mut plan = Plan {
            language: ProjectType::Empty,
            system: "",
            parent: parent.clone(),
            name: String::new(),
            sdk: PathBuf::new(),
            git: false,
            configurations: true,
        };
        for name in ["", ".", "..", "../outside", "a/b", "a\\b", "foo.", "foo "] {
            plan.name = name.into();
            assert!(plan.destination().is_err());
        }
        for language in TYPES {
            plan.language = language;
            let systems = language.systems();
            for &system in if systems.is_empty() {
                &[""][..]
            } else {
                systems
            } {
                plan.system = system;
                plan.name = format!("demo {} {system} project", language.title());
                let root = plan.destination()?;
                fs::create_dir(&root)?;
                plan.scaffold(&root)?;
                assert!(plan.destination().is_err());
                assert!(plan.scaffold(&root).is_err());
                assert!(root.join(language.source()).is_file());
                for file in [".zed/tasks.json", ".zed/debug.json"] {
                    if language == ProjectType::Empty {
                        assert!(!root.join(file).exists());
                    } else {
                        let data = fs::read_to_string(root.join(file))?;
                        assert!(!data.contains(&parent.to_string_lossy().to_string()));
                    }
                }
            }
        }
        plan.name = "minimal".into();
        plan.language = ProjectType::Rust;
        plan.configurations = false;
        let root = plan.destination()?;
        fs::create_dir(&root)?;
        plan.scaffold(&root)?;
        assert!(!root.join(".zed").exists());
        fs::remove_dir_all(parent)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires local SDKs, Gradle and cached Kotlin plugin"]
    fn run_generated_projects() -> Result<()> {
        use ProjectType::*;
        let parent = env::temp_dir().join(format!("ferron-run-{}", std::process::id()));
        fs::create_dir(&parent)?;
        for (language, system, binary, command, args) in [
            (Rust, "Cargo", "rustc", "cargo", &["run", "--offline"][..]),
            (Go, "Go Modules", "go", "go", &["run", "."]),
            (Java, "Maven", "java", "java", &[Java.source()]),
            (JavaScript, "npm", "node", "npm", &["run", "start"]),
            (TypeScript, "npm", "node", "npm", &["run", "start"]),
            (Java, "Gradle", "java", "gradle", &["--offline", "run"]),
            (Kotlin, "Gradle", "java", "gradle", &["--offline", "run"]),
        ] {
            let plan = Plan {
                language,
                system,
                parent: parent.clone(),
                name: format!("demo-{}-{system}", language.title().replace(' ', "-")),
                sdk: tool(binary, None)?,
                git: false,
                configurations: true,
            };
            let (root, _, _) = futures::executor::block_on(plan.check())?;
            futures::executor::block_on(plan.create(&root))?;
            let output = futures::executor::block_on(
                util::command::new_command(command)
                    .args(args)
                    .current_dir(&root)
                    .output(),
            )?;
            ensure!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("Hello, world!"),
                "{}: {}",
                root.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        fs::remove_dir_all(parent)?;
        Ok(())
    }
}
