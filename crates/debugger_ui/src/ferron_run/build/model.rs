use super::super::sdk::Kind;
use anyhow::{Context as _, Result, ensure};
use regex::Regex;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use util::rel_path::RelPath;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ferron_run) enum System {
    Cargo,
    Maven,
    Gradle,
    Npm,
    Pnpm,
    Yarn,
    Go,
    Python,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Build,
    Test,
    Tree,
    Coverage,
    Group,
    Sync,
}
impl Mode {
    pub fn title(self) -> &'static str {
        match self {
            Self::Build => "Build",
            Self::Test => "Tests",
            Self::Tree => "Dependency tree",
            Self::Coverage => "Coverage",
            Self::Group => "Run group",
            Self::Sync => "Sync",
        }
    }
}
impl System {
    pub fn node(root: &Path) -> Result<Self> {
        let file = root.join("package.json");
        let meta = file.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= 2 * 1024 * 1024,
            "Unsupported manifest"
        );
        let package: serde_json::Value = serde_json::from_slice(&std::fs::read(file)?)?;
        let mut selected = match package.get("packageManager") {
            Some(manager) => Some(
                match manager.as_str().and_then(|value| value.split_once('@')) {
                    Some(("npm", _)) => Self::Npm,
                    Some(("pnpm", _)) => Self::Pnpm,
                    Some(("yarn", version))
                        if version
                            .split('.')
                            .next()
                            .and_then(|value| value.parse::<u32>().ok())
                            .is_some_and(|major| major >= 2) =>
                    {
                        Self::Yarn
                    }
                    _ => anyhow::bail!("Use the package manager selected by the project"),
                },
            ),
            None => None,
        };
        for (file, manager) in [
            ("pnpm-lock.yaml", Self::Pnpm),
            ("yarn.lock", Self::Yarn),
            (".yarnrc.yml", Self::Yarn),
            ("package-lock.json", Self::Npm),
            ("npm-shrinkwrap.json", Self::Npm),
        ] {
            let path = root.join(file);
            if path.try_exists()? {
                ensure!(
                    !path.is_symlink() && selected.is_none_or(|value| value == manager),
                    "Use the package manager selected by the project"
                );
                selected = Some(manager);
            }
        }
        ensure!(
            !root.join("bun.lock").try_exists()? && !root.join("bun.lockb").try_exists()?,
            "Use the package manager selected by the project"
        );
        Ok(selected.unwrap_or(Self::Npm))
    }
    pub fn detect(has: impl Fn(&str) -> bool) -> Vec<Self> {
        let mut systems = vec![];
        for (file, system) in [
            ("Cargo.toml", Self::Cargo),
            ("pom.xml", Self::Maven),
            ("go.mod", Self::Go),
            ("pyproject.toml", Self::Python),
        ] {
            if has(file) {
                systems.push(system)
            }
        }
        if [
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ]
        .iter()
        .any(|file| has(file))
        {
            systems.push(Self::Gradle)
        }
        if has("package.json") {
            systems.push(if has("pnpm-lock.yaml") {
                Self::Pnpm
            } else if has("yarn.lock") {
                Self::Yarn
            } else {
                Self::Npm
            })
        }
        systems
    }
    pub fn kind(self) -> Kind {
        match self {
            Self::Cargo => Kind::Rust,
            Self::Maven | Self::Gradle => Kind::Java,
            Self::Go => Kind::Go,
            Self::Python => Kind::Python,
            _ => Kind::Node,
        }
    }
    pub fn program(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Maven => "mvn",
            Self::Gradle => "gradle",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Go => "go",
            Self::Python => "python",
        }
    }
    pub fn wrapper(self) -> Option<&'static str> {
        match self {
            Self::Maven => Some(if cfg!(windows) { "mvnw.cmd" } else { "mvnw" }),
            Self::Gradle => Some(if cfg!(windows) {
                "gradlew.bat"
            } else {
                "gradlew"
            }),
            _ => None,
        }
    }
    pub(super) fn args(self, mode: Mode, failed: &[String]) -> Result<Vec<String>> {
        use System::*;
        let args = match (self, mode) {
            (Cargo, Mode::Build) => "build --color never --message-format short",
            (Cargo, Mode::Test) => "test --color never --message-format short",
            (Cargo, Mode::Tree) => "tree --locked --color never",
            (Maven, Mode::Tree) => "-B dependency:tree",
            (Maven, Mode::Build) => "-B -DskipTests package",
            (Maven, Mode::Test) => "-B test",
            (Gradle, Mode::Build) => "--console=plain assemble",
            (Gradle, Mode::Test) => "--console=plain test",
            (Gradle, Mode::Tree) => "--console=plain dependencies",
            (Npm | Pnpm | Yarn, Mode::Build) => "run build",
            (Npm | Pnpm | Yarn, Mode::Test) => "test",
            (Npm, Mode::Tree) => "ls --all",
            (Pnpm, Mode::Tree) => "list --depth Infinity",
            (Yarn, Mode::Tree) => "info --all --recursive",
            (Go, Mode::Tree) => "mod graph",
            (Go, Mode::Build) => "build ./...",
            (Go, Mode::Test) => "test -v ./...",
            (Python, Mode::Build) => "-m build",
            (Python, Mode::Test) => "-m pytest -v",
            (Python, Mode::Tree) => "-m pip list",
            _ => anyhow::bail!("Unsupported build action"),
        };
        let mut args: Vec<_> = args.split_whitespace().map(str::to_string).collect();
        if !failed.is_empty() {
            ensure!(
                mode == Mode::Test
                    && failed.iter().all(|name| !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || "_:$#.".contains(c))),
                "Unsupported test selector"
            );
            match self {
                Cargo => {
                    args.extend(["--".into(), "--exact".into()]);
                    args.extend_from_slice(failed);
                }
                Maven => args.push(format!("-Dtest={}", failed.join(","))),
                Gradle => {
                    for name in failed {
                        args.extend(["--tests".into(), name.replace('#', ".")])
                    }
                }
                _ => anyhow::bail!("Unsupported test selector"),
            }
        }
        Ok(args)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Location {
    pub file: String,
    pub row: u32,
    pub column: u32,
}
pub(super) fn location(text: &str, root: &Path) -> Option<Location> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\[\w+\]\s*|\s*-->\s*|[ew]:\s*)?(?:file://)?(.+?\.[\w]+):\s*[\[(]?(\d+)(?:[:,]\s*(\d+))?").expect("diagnostic format")
    });
    let captures = RE.captures(text.trim())?;
    let raw = captures.get(1)?.as_str();
    let file = Path::new(raw);
    let file = if file.is_absolute() {
        file.strip_prefix(root).ok()?
    } else {
        file
    };
    let name = file.to_str()?.replace('\\', "/");
    let file = RelPath::from_unix_str(&name)
        .ok()?
        .as_unix_str()
        .to_string();
    Some(Location {
        file,
        row: captures
            .get(2)?
            .as_str()
            .parse::<u32>()
            .ok()?
            .saturating_sub(1),
        column: captures
            .get(3)
            .and_then(|v| v.as_str().parse::<u32>().ok())
            .unwrap_or(1)
            .saturating_sub(1),
    })
}

#[derive(serde::Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(in crate::ferron_run) struct Step {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: PathBuf,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Group {
    #[serde(default)]
    pub before: Vec<Step>,
    pub run: Vec<Step>,
}
impl Group {
    pub fn read(root: &Path) -> Result<Self> {
        let file = root.join(".ferron/compound.json");
        ensure!(
            file.canonicalize()?.starts_with(root.canonicalize()?)
                && file.metadata()?.len() < 65536,
            "Invalid compound configuration"
        );
        let group: Group = serde_json::from_slice(&std::fs::read(file)?)?;
        ensure!(
            !group.run.is_empty() && group.before.len() + group.run.len() <= 16,
            "Invalid compound configuration"
        );
        for step in group.before.iter().chain(&group.run) {
            ensure!(
                !step.program.is_empty()
                    && !step.cwd.is_absolute()
                    && root
                        .join(&step.cwd)
                        .canonicalize()?
                        .starts_with(root.canonicalize()?),
                "Invalid working directory"
            );
        }
        Ok(group)
    }
}

pub(super) fn method_name(display: &str) -> Option<&str> {
    let method = display.split(['(', '[']).next()?.trim();
    (!method.is_empty()
        && method
            .chars()
            .all(|ch| ch.is_alphanumeric() || "_$".contains(ch)))
    .then_some(method)
}

pub(super) fn failed_selector(system: System, display: &str) -> Option<String> {
    if !matches!(system, System::Maven | System::Gradle) {
        return Some(display.into());
    }
    let (class, name) = display.split_once('#')?;
    Some(format!("{class}#{}", method_name(name)?))
}

pub(super) fn junit(text: &str) -> Result<Vec<(String, bool)>> {
    let doc = roxmltree::Document::parse(text)?;
    let mut tests = vec![];
    for case in doc.descendants().filter(|n| n.has_tag_name("testcase")) {
        let Some(class) = case.attribute("classname") else {
            continue;
        };
        let name = case
            .attribute("name")
            .context("Missing test name")?
            .trim_end_matches("()");
        if case.children().any(|c| c.has_tag_name("skipped")) {
            continue;
        }
        tests.push((
            format!("{class}#{name}"),
            case.children()
                .any(|n| n.has_tag_name("failure") || n.has_tag_name("error")),
        ));
    }
    Ok(tests)
}

pub(super) fn coverage(text: &str) -> Result<Vec<(String, u32, bool)>> {
    let mut rows = vec![];
    if text.trim_start().starts_with('<') {
        let xml = text
            .find("<report")
            .and_then(|i| text.get(i..))
            .context("Invalid JaCoCo report")?;
        let doc = roxmltree::Document::parse(xml)?;
        for file in doc.descendants().filter(|n| n.has_tag_name("sourcefile")) {
            let package = file
                .parent()
                .and_then(|p| p.attribute("name"))
                .unwrap_or_default();
            let name = file.attribute("name").context("Invalid source")?;
            let mut groups = file
                .ancestors()
                .filter(|node| node.has_tag_name("group"))
                .filter_map(|node| node.attribute("name"))
                .collect::<Vec<_>>();
            groups.reverse();
            let relative = format!("{package}/{name}");
            let relative = relative.trim_start_matches('/');
            let source = if groups.is_empty() {
                relative.to_owned()
            } else {
                ensure!(
                    groups.iter().all(|group| !group.is_empty()
                        && *group != "."
                        && *group != ".."
                        && !group.contains(['/', '\\', ':'])),
                    "Invalid JaCoCo group"
                );
                let language = if name.ends_with(".kt") {
                    "kotlin"
                } else {
                    "java"
                };
                format!("{}/src/main/{language}/{relative}", groups.join("/"))
            };
            for line in file.children().filter(|n| n.has_tag_name("line")) {
                rows.push((
                    source.clone(),
                    line.attribute("nr").context("Invalid line")?.parse()?,
                    line.attribute("ci")
                        .context("Invalid count")?
                        .parse::<u32>()?
                        > 0,
                ));
            }
        }
    } else {
        let mut source = None;
        for line in text.lines() {
            if let Some(path) = line.strip_prefix("SF:") {
                source = Some(path)
            }
            if line == "end_of_record" {
                source = None
            }
            if let Some(data) = line.strip_prefix("DA:") {
                let mut parts = data.split(',');
                rows.push((
                    source.context("Missing source")?.into(),
                    parts.next().context("Missing line")?.parse()?,
                    parts.next().context("Missing count")?.parse::<u64>()? > 0,
                ));
            }
        }
    }
    ensure!(!rows.is_empty(), "No report found");
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_build_tools_and_selectors() -> Result<()> {
        assert_eq!(
            System::detect(|file| matches!(file, "package.json" | "pnpm-lock.yaml" | "Cargo.toml")),
            [System::Cargo, System::Pnpm]
        );
        let failed = ["nested::test".to_string()];
        assert!(
            System::Cargo
                .args(Mode::Test, &failed)?
                .ends_with(&["--exact".into(), "nested::test".into()])
        );
        assert!(
            System::Gradle
                .args(Mode::Test, &["a.Test#example".into()])?
                .ends_with(&["--tests".into(), "a.Test.example".into()])
        );
        assert!(
            System::Maven
                .args(Mode::Test, &["-Doption".into()])
                .is_err()
        );
        Ok(())
    }
    #[test]
    fn diagnostics_are_relative_to_the_module() -> Result<()> {
        let root = Path::new("workspace");
        let item = location("src/main.rs:7:2: error", root).context("Rust diagnostic")?;
        assert_eq!(
            (item.file.as_str(), item.row, item.column),
            ("src/main.rs", 6, 1)
        );
        assert!(location("../other/src.rs:1:1", root).is_none());
        let item =
            location("[ERROR] src/Test.java:[5,9] missing", root).context("Java diagnostic")?;
        assert_eq!((item.row, item.column), (4, 8));
        Ok(())
    }
    #[test]
    fn imported_reports() -> Result<()> {
        assert_eq!(
            coverage("SF:src/lib.rs\nDA:9,0\nend_of_record")?,
            [("src/lib.rs".into(), 9, false)]
        );
        assert!(coverage("DA:1,0").is_err());
        assert_eq!(
            coverage(
                "<report><package name='a'><sourcefile name='A.kt'><line nr='7' ci='2'/></sourcefile></package></report>"
            )?,
            [("a/A.kt".into(), 7, true)]
        );
        assert_eq!(
            junit(
                "<testsuite><testcase classname='A' name='ok()'/><testcase classname='A' name='bad'><failure/></testcase></testsuite>"
            )?,
            [("A#ok".into(), false), ("A#bad".into(), true)]
        );
        Ok(())
    }
}

pub(super) fn dependency(line: &str) -> Option<(usize, &str)> {
    let line = line.strip_prefix("[INFO] ").unwrap_or(line);
    let (position, marker) = [
        "├── ",
        "└── ",
        "+--- ",
        "\\--- ",
        "+- ",
        "\\- ",
        "├─ ",
        "└─ ",
    ]
    .into_iter()
    .filter_map(|marker| Some((line.find(marker)?, marker)))
    .min_by_key(|(index, _)| *index)?;
    let prefix = line.get(..position)?;
    if !prefix.chars().all(|ch| matches!(ch, ' ' | '│' | '|')) {
        return None;
    }
    let width = marker.chars().count();
    let depth = prefix.chars().count() / width;
    let label = line.get(position + marker.len()..)?.trim();
    (!label.is_empty()).then_some((depth, label))
}

#[test]
fn dependency_paths() {
    assert_eq!(dependency("│   └── serde v1"), Some((1, "serde v1")));
    assert_eq!(
        dependency("[INFO] |  +- a:b:jar:1.0:compile"),
        Some((1, "a:b:jar:1.0:compile"))
    );
    assert_eq!(
        dependency("     +--- org:lib:1 -> 2"),
        Some((1, "org:lib:1 -> 2"))
    );
    assert_eq!(dependency("error: bad"), None);
}

pub(super) fn test_result(line: &str) -> Option<(&str, bool, Option<&str>)> {
    let (name, status) = line.strip_prefix("test ")?.rsplit_once(" ... ")?;
    let (status, duration) = if let Some((status, timed)) = status.split_once(" <") {
        let duration = timed.strip_suffix('>')?;
        let seconds = duration.strip_suffix('s')?.parse::<f64>().ok()?;
        if !seconds.is_finite() || seconds < 0. {
            return None;
        }
        (status, Some(duration))
    } else {
        (status, None)
    };
    match status {
        "ok" => Some((name, false, duration)),
        "FAILED" => Some((name, true, duration)),
        _ => None,
    }
}

pub(super) fn dependency_path(branch: &mut Vec<String>, line: &str) -> Option<String> {
    let (depth, dependency) = dependency(line)?;
    branch.truncate(depth);
    if depth != branch.len() || depth > 64 {
        return None;
    }
    branch.push(dependency.chars().take(200).collect());
    Some(branch.join(" → "))
}

#[test]
fn rust_results_with_and_without_report_time() {
    assert_eq!(
        test_result("test math::sum ... ok <0.003s>"),
        Some(("math::sum", false, Some("0.003s")))
    );
    assert_eq!(
        test_result("test math::sum ... FAILED"),
        Some(("math::sum", true, None))
    );
    assert_eq!(test_result("test math::sum ... ok <NaNs>"), None);
}

#[test]
fn repeated_subtrees_do_not_inherit_the_previous_branch() {
    let mut branch = Vec::new();
    for index in 0..10000 {
        let parent = format!("module-{index}");
        assert_eq!(
            dependency_path(&mut branch, &format!("+--- {parent}")).as_deref(),
            Some(parent.as_str())
        );
        assert_eq!(
            dependency_path(&mut branch, "|    +--- shared:lib:1 -> 2 (*)"),
            Some(format!("{parent} → shared:lib:1 -> 2 (*)"))
        );
    }
}
