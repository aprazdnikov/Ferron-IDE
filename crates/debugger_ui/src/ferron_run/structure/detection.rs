use super::*;
use anyhow::{Context as _, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Profile {
    pub(super) languages: BTreeMap<String, String>,
    pub(super) tools: BTreeMap<String, BTreeSet<String>>,
    managers: BTreeMap<String, BTreeSet<String>>,
    pins: BTreeMap<String, BTreeSet<String>>,
    minimum: BTreeMap<String, String>,
    pub(super) invalid: BTreeSet<String>,
}

pub(super) fn marker(file: &str) -> bool {
    matches!(
        file,
        "Cargo.toml"
            | "Cargo.lock"
            | "rust-toolchain.toml"
            | "rust-toolchain"
            | "package.json"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | ".yarnrc.yml"
            | "bun.lock"
            | "bun.lockb"
            | ".nvmrc"
            | ".node-version"
            | "tsconfig.json"
            | "pyproject.toml"
            | "requirements.txt"
            | "uv.lock"
            | "poetry.lock"
            | "Pipfile"
            | "Pipfile.lock"
            | ".python-version"
            | "go.mod"
            | "go.sum"
            | "go.work"
            | ".go-version"
            | "pom.xml"
            | "settings.gradle"
            | "settings.gradle.kts"
            | "build.gradle"
            | "build.gradle.kts"
            | "gradle.lockfile"
            | ".java-version"
            | ".tool-versions"
    )
}

fn tool(name: &str) -> Option<&'static str> {
    match name {
        "rust" => Some("Rust"),
        "node" | "nodejs" => Some("Node.js"),
        "python" => Some("Python"),
        "go" | "golang" => Some("Go"),
        "java" => Some("JDK"),
        "gradle" => Some("Gradle"),
        "maven" => Some("Maven"),
        _ => None,
    }
}

// Partial pins like 20 and 20.12 agree on the components they both specify.
fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    let numeric = |s: &str| {
        s.split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>()
            .ok()
    };
    let left = numeric(left)?;
    let right = numeric(right)?;
    let length = left.len().min(right.len());
    Some(left.iter().take(length).cmp(right.iter().take(length)))
}

impl Profile {
    fn record(&mut self, name: &'static str, file: &str, value: &str) {
        let value = value.trim();
        let reason = if value.is_empty() {
            file.to_owned()
        } else {
            format!("{file} · {}", value.chars().take(100).collect::<String>())
        };
        self.tools.entry(name.into()).or_default().insert(reason);
    }
    fn pin(&mut self, name: &'static str, file: &str, value: &str) {
        self.record(name, file, value);
        let version = value.trim().trim_start_matches('v');
        if !version.is_empty() && version.len() <= 100 {
            self.pins
                .entry(name.into())
                .or_default()
                .insert(version.into());
        }
    }
    fn manager(&mut self, ecosystem: &'static str, name: &'static str, file: &str, version: &str) {
        self.managers
            .entry(ecosystem.into())
            .or_default()
            .insert(name.into());
        self.record(name, file, version);
    }
    fn minimum(&mut self, name: &'static str, value: &str) {
        let version = value.trim();
        if version.len() <= 32 && version.split('.').all(|part| part.parse::<u32>().is_ok()) {
            self.minimum.insert(name.into(), version.into());
        }
    }

    pub(super) fn conflicts(&self) -> Vec<String> {
        let mut conflicts = vec![];
        for (name, values) in &self.managers {
            if values.len() > 1 {
                conflicts.push(format!(
                    "{name} · {}",
                    values.iter().cloned().collect::<Vec<_>>().join(" / ")
                ));
            }
        }
        for (name, versions) in &self.pins {
            let incompatible = versions.iter().any(|first| {
                versions.iter().any(|second| {
                    first != second
                        && compare_versions(first, second).is_none_or(|order| !order.is_eq())
                })
            });
            if let Some(minimum) = self.minimum.get(name) {
                for selected in versions {
                    if compare_versions(selected, minimum).is_some_and(|order| order.is_lt()) {
                        conflicts.push(format!("{name} · {selected} < {minimum}"));
                    }
                }
            }
            if incompatible {
                conflicts.push(format!(
                    "{name} · {}",
                    versions.iter().cloned().collect::<Vec<_>>().join(" / ")
                ));
            }
        }
        conflicts
    }

    fn inspect(&mut self, root: &Path, path: &RelPath) -> Result<()> {
        let file = path.file_name().context("Missing filename")?;
        let absolute = root.join(path.as_std_path());
        let meta = absolute.symlink_metadata()?;
        ensure!(
            meta.is_file() && absolute.canonicalize()?.starts_with(root),
            "Unsupported manifest"
        );
        let read = || -> Result<String> {
            ensure!(meta.len() <= 2 * 1024 * 1024, "Unsupported manifest");
            Ok(std::fs::read_to_string(&absolute)?)
        };
        match file {
            "package.json" => {
                let manifest: serde_json::Value = serde_json::from_str(&read()?)?;
                ensure!(manifest.is_object(), "Invalid manifest");
                self.record(
                    "Node.js",
                    file,
                    manifest["engines"]["node"].as_str().unwrap_or_default(),
                );
                if let Some(version) = manifest["engines"]["node"]
                    .as_str()
                    .and_then(|value| value.strip_prefix(">="))
                {
                    self.minimum("Node.js", version);
                }
                if let Some(manager) = manifest.get("packageManager") {
                    let (name, version) = manager
                        .as_str()
                        .and_then(|v| v.split_once('@'))
                        .context("Invalid manifest")?;
                    let name = match name {
                        "npm" => "npm",
                        "yarn" => "Yarn",
                        "pnpm" => "pnpm",
                        "bun" => "Bun",
                        _ => anyhow::bail!("Invalid manifest"),
                    };
                    ensure!(!version.is_empty(), "Invalid manifest");
                    self.manager("Node.js", name, file, version);
                }
            }
            "yarn.lock" | ".yarnrc.yml" => self.manager("Node.js", "Yarn", file, ""),
            "package-lock.json" | "npm-shrinkwrap.json" => self.manager("Node.js", "npm", file, ""),
            "pnpm-lock.yaml" => self.manager("Node.js", "pnpm", file, ""),
            "bun.lock" | "bun.lockb" => self.manager("Node.js", "Bun", file, ""),
            "tsconfig.json" => {
                self.languages.insert("TypeScript".into(), file.into());
            }
            "pyproject.toml" | "Cargo.toml" | "rust-toolchain.toml" => {
                let doc: toml::Value = toml::from_str(&read()?)?;
                let field = |section: &str, key: &str| doc.get(section)?.get(key)?.as_str();
                match file {
                    "pyproject.toml" => {
                        self.record(
                            "Python",
                            file,
                            field("project", "requires-python").unwrap_or_default(),
                        );
                        if let Some(version) = field("project", "requires-python")
                            .and_then(|value| value.strip_prefix(">="))
                        {
                            self.minimum("Python", version);
                        }
                        for (key, name) in [("poetry", "Poetry"), ("uv", "uv")] {
                            if doc.get("tool").and_then(|tools| tools.get(key)).is_some() {
                                self.manager("Python", name, file, "");
                            }
                        }
                    }
                    "Cargo.toml" => {
                        if let Some(version) = field("package", "rust-version") {
                            self.minimum("Rust", version);
                        }
                        self.record(
                            "Cargo",
                            file,
                            field("package", "rust-version")
                                .map(|v| format!("Rust ≥ {v}"))
                                .as_deref()
                                .unwrap_or_default(),
                        )
                    }
                    _ => self.pin(
                        "Rust",
                        file,
                        field("toolchain", "channel").context("Invalid manifest")?,
                    ),
                }
            }
            "Cargo.lock" => self.record("Cargo", file, ""),
            "requirements.txt" => self.record("pip", file, ""),
            "uv.lock" => self.manager("Python", "uv", file, ""),
            "poetry.lock" => self.manager("Python", "Poetry", file, ""),
            "Pipfile" | "Pipfile.lock" => self.manager("Python", "Pipenv", file, ""),
            "go.mod" | "go.work" => {
                let text = read()?;
                let mut declared = false;
                for line in text.lines() {
                    let mut words = line.split_whitespace();
                    match (words.next(), words.next()) {
                        (Some("go"), Some(version)) => {
                            declared = true;
                            self.minimum("Go", version);
                            self.record("Go", file, &format!("≥ {version}"))
                        }
                        (Some("toolchain"), Some(version)) => self.record("Go", file, version),
                        _ => {}
                    }
                }
                if !declared {
                    self.record("Go", file, "");
                }
            }
            "go.sum" => self.record("Go", file, ""),
            "pom.xml" => {
                let text = read()?;
                let doc = roxmltree::Document::parse(&text)?;
                self.manager("JVM", "Maven", file, "");
                for node in doc
                    .root_element()
                    .children()
                    .filter(|n| n.has_tag_name("properties"))
                    .flat_map(|node| node.children())
                {
                    if matches!(
                        node.tag_name().name(),
                        "java.version" | "maven.compiler.release" | "maven.compiler.source"
                    ) && let Some(value) = node.text()
                    {
                        self.record("JDK", file, value);
                    }
                }
            }
            "settings.gradle"
            | "settings.gradle.kts"
            | "build.gradle"
            | "build.gradle.kts"
            | "gradle.lockfile" => self.manager("JVM", "Gradle", file, ""),
            ".tool-versions" => {
                for line in read()?.lines() {
                    let mut words = line.split_whitespace();
                    if let (Some(name), Some(version)) = (words.next().and_then(tool), words.next())
                    {
                        self.pin(name, file, version);
                    }
                }
            }
            _ => {
                let name = match file {
                    ".java-version" => "JDK",
                    ".go-version" => "Go",
                    ".nvmrc" | ".node-version" => "Node.js",
                    ".python-version" => "Python",
                    "rust-toolchain" => "Rust",
                    _ => return Ok(()),
                };
                let text = read()?;
                let version = text
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty() && !line.starts_with('#'))
                    .context("Invalid manifest")?;
                self.pin(name, file, version);
            }
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Cache {
    modules: BTreeMap<String, (Vec<String>, Profile)>,
}
pub(super) fn cache_key(root: &Path) -> String {
    format!("ferron.detection.v1:{}", root.display())
}

impl Profile {
    fn summary(&self) -> String {
        self.tools
            .iter()
            .map(|(name, values)| {
                format!(
                    "{name} {}",
                    values.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            })
            .chain(self.invalid.iter().map(|name| format!("! {name}")))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}
#[cfg(test)]
pub(super) fn detect<I: Iterator<Item = Arc<RelPath>>>(
    root: &Path,
    entries: impl Fn() -> I,
) -> BTreeMap<Arc<RelPath>, Profile> {
    incremental(root, entries, Cache::default()).0
}

pub(super) fn incremental<I: Iterator<Item = Arc<RelPath>>>(
    root: &Path,
    entries: impl Fn() -> I,
    mut previous: Cache,
) -> (BTreeMap<Arc<RelPath>, Profile>, Cache, Vec<String>) {
    let mut profiles = BTreeMap::<Arc<RelPath>, Profile>::new();
    let mut cache = Cache::default();
    let baseline = !previous.modules.is_empty();
    let mut changes = Vec::new();
    let canonical = root.canonicalize();
    let files = || {
        entries().filter(|path| {
            !path.as_unix_str().split('/').any(|part| {
                matches!(
                    part,
                    ".git" | ".gradle" | "node_modules" | ".venv" | "target" | "__pycache__"
                )
            })
        })
    };
    let mut modules = BTreeMap::<Arc<RelPath>, Vec<Arc<RelPath>>>::new();
    for path in files().filter(|path| path.file_name().is_some_and(marker)) {
        modules
            .entry(Arc::from(path.parent().unwrap_or(RelPath::empty())))
            .or_default()
            .push(path);
    }
    for (directory, paths) in modules {
        let name = directory.as_unix_str();
        let stamps = paths
            .iter()
            .map(|path| {
                let file = root.join(path.as_std_path());
                let metadata = file.symlink_metadata().ok()?;
                if !metadata.is_file()
                    || !file
                        .canonicalize()
                        .ok()?
                        .starts_with(canonical.as_ref().ok()?)
                {
                    return None;
                }
                Some(format!(
                    "{}:{}:{:?}",
                    path.as_unix_str(),
                    metadata.len(),
                    metadata.modified().ok()?
                ))
            })
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
        let old = previous.modules.remove(name);
        let mut profile = Profile::default();
        if let Some((_, saved)) = old.as_ref().filter(|(known, saved)| {
            !stamps.is_empty() && *known == stamps && saved.invalid.is_empty()
        }) {
            profile = saved.clone();
        } else {
            for path in paths {
                if !canonical
                    .as_ref()
                    .is_ok_and(|root| profile.inspect(root, &path).is_ok())
                {
                    profile
                        .invalid
                        .insert(path.file_name().unwrap_or_default().into());
                }
            }
            if baseline {
                let before = old.map(|(_, saved)| saved.summary()).unwrap_or_default();
                let after = profile.summary();
                if before != after {
                    changes.push(format!("{name}/   {before} → {after}"));
                }
            }
        }
        cache.modules.insert(name.into(), (stamps, profile.clone()));
        profiles.insert(directory, profile);
    }
    for (name, (_, old)) in previous.modules {
        changes.push(format!("− {name}/   {}", old.summary()));
    }
    profiles.retain(|_, profile| {
        !profile.tools.is_empty() || !profile.languages.is_empty() || !profile.invalid.is_empty()
    });
    for path in files() {
        let Some((_, extension)) = path.as_unix_str().rsplit_once('.') else {
            continue;
        };
        let language = match extension {
            "rs" => "Rust",
            "go" => "Go",
            "py" | "pyi" => "Python",
            "java" => "Java",
            "kt" => "Kotlin",
            "ts" | "tsx" | "mts" | "cts" => "TypeScript",
            "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
            _ => continue,
        };
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if let Some(profile) = profiles.get_mut(dir) {
                profile
                    .languages
                    .entry(language.into())
                    .or_insert_with(|| path.as_unix_str().to_owned());
                break;
            }
            parent = dir.parent();
        }
    }
    for profile in profiles.values_mut() {
        for (name, language) in [
            ("Cargo", "Rust"),
            ("Go", "Go"),
            ("pip", "Python"),
            ("Python", "Python"),
            ("Poetry", "Python"),
            ("uv", "Python"),
            ("Pipenv", "Python"),
        ] {
            if let Some(reason) = profile.tools.get(name).and_then(|reasons| reasons.first()) {
                profile
                    .languages
                    .entry(language.into())
                    .or_insert_with(|| reason.clone());
            }
        }
    }
    (profiles, cache, changes)
}

impl Structure {
    pub(super) fn detection_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let language = UiLanguage::current(cx);
        let colors = cx.theme().colors().clone();
        let filter = self.filter.read(cx).text(cx).to_lowercase();
        let mut list = v_flex()
            .id("detected-projects")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for change in &self.detection_changes {
            list = list.child(
                div().py_1().child(
                    Label::new(change.clone())
                        .color(Color::Accent)
                        .size(LabelSize::Small),
                ),
            );
        }
        let mut count = 0;
        for (index, (directory, profile)) in self.profiles.iter().enumerate() {
            let name = if directory.is_empty() {
                language.translate("Project root")
            } else {
                directory.as_unix_str()
            };
            let conflicts = profile.conflicts();
            let issues = !conflicts.is_empty() || !profile.invalid.is_empty();
            let matches = |value: &str| value.to_lowercase().contains(&filter);
            if !filter.is_empty()
                && !matches(name)
                && !profile
                    .languages
                    .iter()
                    .any(|(key, value)| matches(key) || matches(value))
                && !profile
                    .tools
                    .iter()
                    .any(|(key, values)| matches(key) || values.iter().any(|value| matches(value)))
                && !profile.invalid.iter().any(|value| matches(value))
            {
                continue;
            }
            count += 1;
            let path = directory.clone();
            let mut section = v_flex()
                .w_full()
                .flex_none()
                .border_b_1()
                .border_color(colors.border_variant)
                .py_2()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Icon::new(if issues {
                                IconName::Warning
                            } else {
                                IconName::Box
                            })
                            .size(IconSize::Small)
                            .color(if issues {
                                Color::Warning
                            } else {
                                Color::Muted
                            }),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(name.to_owned())
                                    .weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            ),
                        )
                        .child(
                            Button::new(("detected-sdk", index), language.translate("SDKs"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.page = Page::Sdks;
                                    this.choose(path.clone(), cx);
                                })),
                        ),
                );
            for conflict in conflicts {
                section = section.child(
                    Label::new(format!(
                        "{} · {conflict}",
                        language.translate("Conflicting settings")
                    ))
                    .color(Color::Warning),
                );
            }
            for file in &profile.invalid {
                section = section.child(
                    Label::new(format!(
                        "{} · {file}",
                        language.translate("Cannot read project file")
                    ))
                    .color(Color::Error),
                );
            }
            let mut rows = profile.tools.clone();
            for (language, source) in &profile.languages {
                rows.entry(language.clone())
                    .or_default()
                    .insert(source.clone());
            }
            for (key, sources) in rows {
                let value = sources.into_iter().collect::<Vec<_>>().join("   ·   ");
                section =
                    section.child(
                        h_flex()
                            .pl_5()
                            .gap_2()
                            .child(div().w(px(112.)).flex_none().child(Label::new(key)))
                            .child(div().flex_1().min_w_0().child(
                                Label::new(value).size(LabelSize::Small).color(Color::Muted),
                            )),
                    );
            }
            list = list.child(section);
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new(format!(
                        "{} ({count})",
                        language.translate("Modules")
                    )))
                    .child(div().flex_1().child(self.filter.clone()))
                    .child(
                        Button::new("detect-refresh", language.translate("Refresh"))
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.select(this.tree.clone(), cx)),
                            ),
                    ),
            )
            .when(count == 0 && !self.busy, |view| {
                view.child(Label::new(language.translate("No matching paths")).color(Color::Muted))
            })
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn branch_changes_preserve_unaffected_modules() -> Result<()> {
        let root = std::env::temp_dir().join(format!("ferron-branch-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| {
            let paths = [
                RelPath::from_unix_str(".nvmrc")?.into_arc(),
                RelPath::from_unix_str("lib/.nvmrc")?.into_arc(),
            ];
            fs::create_dir(root.join("lib"))?;
            fs::write(root.join(".nvmrc"), "18")?;
            fs::write(root.join("lib/.nvmrc"), "20")?;
            let (_, cache, _) = incremental(&root, || paths.iter().cloned(), Cache::default());
            let previous = serde_json::from_str(&serde_json::to_string(&cache)?)?;
            fs::write(root.join(".nvmrc"), "22.0")?;
            let (_, cache, changes) = incremental(&root, || paths.iter().cloned(), previous);
            assert_eq!(changes.len(), 1);
            assert!(
                changes
                    .iter()
                    .any(|change| change.contains("18") && change.contains("22.0"))
            );
            assert!(
                incremental(&root, || paths.iter().cloned(), cache)
                    .2
                    .is_empty()
            );
            anyhow::Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
    #[test]
    fn mixed_project_explains_local_choices_without_running_scripts() -> Result<()> {
        let root = std::env::temp_dir().join(format!("ferron-analysis-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| {
            let fixture = [
                ("Cargo.toml", "[package]\nname='app'\nrust-version='1.85'"),
                ("rust-toolchain.toml", "[toolchain]\nchannel='1.90.0'"),
                (
                    "web/package.json",
                    r#"{"scripts":{"postinstall":"touch executed"},"packageManager":"pnpm@10.0.0","engines":{"node":">=20"}}"#,
                ),
                ("web/yarn.lock", ""),
                ("web/.nvmrc", "v20"),
                ("web/.tool-versions", "nodejs 22.1.0"),
                ("web/src/main.ts", ""),
                ("web/node_modules/example/package.json", "{}"),
                (
                    "api/go.mod",
                    "module example.com/api\ngo 1.24\ntoolchain go1.24.2",
                ),
                ("api/go.sum", ""),
                (
                    "api/tools/pyproject.toml",
                    "[project]\nrequires-python='>=3.12'",
                ),
                ("api/tools/uv.lock", ""),
                ("api/tools/poetry.lock", ""),
                ("jvm/build.gradle.kts", "error(\"must not execute\")"),
                ("jvm/src/main/kotlin/Foo.kt", ""),
                ("jvm/src/main/java/Bar.java", ""),
                (
                    "jvm/pom.xml",
                    "<project><properties><java.version>21</java.version></properties></project>",
                ),
                ("bad/package.json", "{"),
                ("target/debug/Cargo.toml", ""),
            ];
            let mut paths = Vec::new();
            for (file, text) in fixture {
                let path = root.join(file);
                fs::create_dir_all(path.parent().context("missing parent")?)?;
                fs::write(path, text)?;
                paths.push(RelPath::from_unix_str(file)?.into_arc());
            }
            let profiles = detect(&root, || paths.iter().rev().cloned());
            let get = |name: &str| -> Result<&Profile> {
                profiles
                    .get(RelPath::from_unix_str(name)?)
                    .context("missing module")
            };
            assert_eq!(profiles.len(), 6);
            let rust = get("")?;
            assert_eq!(rust.languages.keys().cloned().collect::<Vec<_>>(), ["Rust"]);
            assert!(
                rust.tools
                    .get("Rust")
                    .is_some_and(|sources| sources.contains("rust-toolchain.toml · 1.90.0"))
            );
            let web = get("web")?;
            assert_eq!(web.conflicts().len(), 2);
            assert!(web.languages.contains_key("TypeScript"));
            assert!(
                get("api")?
                    .tools
                    .get("Go")
                    .is_some_and(|sources| sources.contains("go.mod · go1.24.2"))
            );
            assert_eq!(get("api/tools")?.conflicts().len(), 1);
            let jvm = get("jvm")?;
            assert!(jvm.languages.contains_key("Kotlin") && jvm.languages.contains_key("Java"));
            assert_eq!(jvm.conflicts().len(), 1);
            assert!(get("bad")?.invalid.contains("package.json"));
            assert!(!root.join("web/executed").exists());
            for (file, text) in fixture {
                assert_eq!(fs::read_to_string(root.join(file))?, text);
            }
            anyhow::Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_and_oversized_manifests() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("ferron-analysis-limits-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| {
            fs::write(root.join("private"), "22")?;
            std::os::unix::fs::symlink(root.join("private"), root.join(".nvmrc"))?;
            fs::File::create(root.join("package.json"))?.set_len(2 * 1024 * 1024 + 1)?;
            let paths = [
                RelPath::from_unix_str(".nvmrc")?.into_arc(),
                RelPath::from_unix_str("package.json")?.into_arc(),
            ];
            let profiles = detect(&root, || paths.iter().cloned());
            let profile = profiles.get(RelPath::empty()).context("Missing issues")?;
            assert_eq!(profile.invalid.len(), 2);
            assert!(profile.tools.is_empty());
            anyhow::Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn compatible_node_pins_and_identical_managers_are_not_conflicts() {
        let mut profile = Profile::default();
        profile.pin("Node.js", ".nvmrc", "v20");
        profile.pin("Node.js", ".node-version", "20.12.1");
        profile.manager("Node.js", "Yarn", "package.json", "4");
        profile.manager("Node.js", "Yarn", "yarn.lock", "");
        assert!(profile.conflicts().is_empty());
        profile.minimum("Node.js", "20.15");
        assert_eq!(profile.conflicts(), ["Node.js · 20.12.1 < 20.15"]);
    }
}
