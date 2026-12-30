mod links;
use anyhow::{Context as _, Result, ensure};
use globset::GlobBuilder;
pub(super) use links::{Change, ancestors, prepare};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, LazyLock},
};
use util::rel_path::RelPath;

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
struct Manifest {
    name: String,
    version: String,
    files: Vec<String>,
    members: Vec<String>,
    exclude: Vec<String>,
    dependencies: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    kind: &'static str,
    base: String,
    name: String,
    version: String,
    files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Module {
    members: Vec<Member>,
    pub path: Arc<RelPath>,
    pub labels: BTreeSet<String>,
    pub links: BTreeSet<String>,
}

fn parse(file: &str, text: &str) -> Result<Manifest> {
    let mut data = Manifest::default();
    match file {
        "Cargo.toml" => {
            let value: toml::Value = toml::from_str(text)?;
            data.name = value
                .get("package")
                .and_then(|p| p.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .into();
            if let Some(workspace) = value.get("workspace") {
                for (key, items) in [
                    ("members", &mut data.members),
                    ("exclude", &mut data.exclude),
                ] {
                    if let Some(list) = workspace.get(key).and_then(|v| v.as_array()) {
                        items.extend(list.iter().filter_map(|v| v.as_str().map(String::from)))
                    }
                }
            }
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(table) = value.get(key).and_then(|v| v.as_table()) {
                    for (name, dep) in table {
                        if dep.get("path").is_some()
                            || dep.get("workspace").and_then(|v| v.as_bool()) == Some(true)
                        {
                            data.dependencies.insert(
                                dep.get("package")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(name)
                                    .into(),
                            );
                        }
                    }
                }
            }
        }
        "package.json" => {
            let value: serde_json::Value = serde_json::from_str(text)?;
            data.name = value["name"].as_str().unwrap_or_default().into();
            let workspaces = &value["workspaces"];
            if let Some(list) = workspaces
                .as_array()
                .or_else(|| workspaces["packages"].as_array())
            {
                for pattern in list.iter().filter_map(|v| v.as_str()) {
                    if let Some(exclude) = pattern.strip_prefix('!') {
                        data.exclude.push(exclude.into())
                    } else {
                        data.members.push(pattern.into())
                    }
                }
            }
            for key in [
                "dependencies",
                "devDependencies",
                "peerDependencies",
                "optionalDependencies",
            ] {
                if let Some(table) = value[key].as_object() {
                    data.dependencies.extend(table.keys().cloned())
                }
            }
        }
        "pom.xml" => {
            let doc = roxmltree::Document::parse(text)?;
            let root = doc.root_element();
            let child = |node: roxmltree::Node<'_, '_>, key: &str| {
                node.children()
                    .find(|n| n.has_tag_name(key))
                    .and_then(|n| n.text())
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            };
            let group = child(root, "groupId");
            let group = if group.is_empty() {
                root.children()
                    .find(|n| n.has_tag_name("parent"))
                    .map(|n| child(n, "groupId"))
                    .unwrap_or_default()
            } else {
                group
            };
            data.version = child(root, "version");
            if data.version.is_empty() {
                data.version = root
                    .children()
                    .find(|node| node.has_tag_name("parent"))
                    .map(|node| child(node, "version"))
                    .unwrap_or_default();
            }
            data.name = format!("{group}:{}", child(root, "artifactId"));
            for block in root.children() {
                if block.has_tag_name("modules") {
                    data.members.extend(
                        block
                            .children()
                            .filter(|n| n.has_tag_name("module"))
                            .filter_map(|n| n.text())
                            .map(|s| s.trim().into()),
                    );
                } else if block.has_tag_name("dependencies") {
                    for dep in block.children().filter(|n| n.has_tag_name("dependency")) {
                        data.dependencies.insert(format!(
                            "{}:{}",
                            child(dep, "groupId"),
                            child(dep, "artifactId")
                        ));
                    }
                }
            }
        }
        _ => {
            static INCLUDE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"(?m)^\s*include(?:\s*\(([^)]*)\)|[ \t]+([^\n;]+))"#)
                    .expect("constant include pattern")
            });
            static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"["'](:?[\w.:-]+)["']"#).expect("constant path pattern")
            });
            static PROJECT: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"\bproject\s*\(\s*(?:path\s*[:=]\s*)?["'](:[\w.:-]+)["']"#)
                    .expect("constant project pattern")
            });
            let code = text
                .lines()
                .map(|line| line.split("//").next().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n");
            for declaration in INCLUDE.find_iter(&code) {
                for (_, [path]) in QUOTED
                    .captures_iter(declaration.as_str())
                    .map(|c| c.extract())
                {
                    data.members
                        .push(path.trim_start_matches(':').replace(':', "/"));
                }
            }
            for (_, [name]) in PROJECT.captures_iter(&code).map(|c| c.extract()) {
                data.dependencies.insert(name.into());
            }
        }
    }
    Ok(data)
}

fn patterns(list: &[String]) -> Result<globset::GlobSet> {
    let mut builder = globset::GlobSetBuilder::new();
    for pattern in list {
        builder.add(
            GlobBuilder::new(pattern.trim_start_matches("./").trim_end_matches('/'))
                .literal_separator(true)
                .build()?,
        );
    }
    Ok(builder.build()?)
}

#[derive(Debug)]
pub(super) struct Issue {
    pub path: Option<Arc<RelPath>>,
    pub message: String,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct ManifestCache(BTreeMap<String, (u64, Manifest)>);

pub(super) fn discover(
    root: &Path,
    files: impl Iterator<Item = Arc<RelPath>>,
) -> (Vec<Module>, Vec<Issue>) {
    discover_cached(root, files, &mut ManifestCache::default())
}

pub(super) fn discover_cached(
    root: &Path,
    files: impl Iterator<Item = Arc<RelPath>>,
    cache: &mut ManifestCache,
) -> (Vec<Module>, Vec<Issue>) {
    let mut previous = std::mem::take(&mut cache.0);
    let mut errors = Vec::new();
    let mut manifests = BTreeMap::new();
    let canonical = match root.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            return (
                vec![],
                vec![Issue {
                    path: None,
                    message: error.to_string(),
                }],
            );
        }
    };
    for path in files {
        let file = path.file_name().unwrap_or_default();
        let kind = match file {
            "pom.xml" => "Maven",
            "Cargo.toml" => "Cargo",
            "package.json" => "npm",
            "settings.gradle" | "settings.gradle.kts" | "build.gradle" | "build.gradle.kts" => {
                "Gradle"
            }
            _ => continue,
        };
        let directory = path
            .parent()
            .unwrap_or(RelPath::empty())
            .as_unix_str()
            .to_string();
        let mut load = || -> Result<Manifest> {
            let absolute = root.join(path.as_std_path());
            let meta = absolute.symlink_metadata()?;
            ensure!(
                meta.is_file()
                    && meta.len() <= 2 * 1024 * 1024
                    && absolute.canonicalize()?.starts_with(&canonical),
                "Unsupported manifest"
            );
            use std::hash::{DefaultHasher, Hasher as _};
            let text = std::fs::read_to_string(absolute)?;
            let mut hash = DefaultHasher::new();
            hash.write(text.as_bytes());
            let stamp = hash.finish();
            let key = path.as_unix_str();
            let manifest = match previous.remove(key) {
                Some((known, data)) if known == stamp => data,
                _ => parse(file, &text).context("Invalid manifest")?,
            };
            cache.0.insert(key.to_owned(), (stamp, manifest.clone()));
            Ok(manifest)
        };
        match load() {
            Ok(data) => {
                let entry = manifests
                    .entry((kind, directory))
                    .or_insert_with(Manifest::default);
                if !file.starts_with("settings.") {
                    entry.files.push(file.to_owned());
                }
                entry.version = data.version;
                entry.name = data.name;
                entry.dependencies.extend(data.dependencies);
                entry.members.extend(data.members);
                entry.exclude.extend(data.exclude);
            }
            Err(error) => errors.push(Issue {
                path: Some(path.clone()),
                message: format!("{}: {error:#}", path.as_unix_str()),
            }),
        }
    }
    let mut modules = BTreeMap::new();
    for ((kind, base), workspace) in &manifests {
        if workspace.members.is_empty() {
            continue;
        }
        let (members, exclude) = match patterns(&workspace.members)
            .and_then(|members| Ok((members, patterns(&workspace.exclude)?)))
        {
            Ok(pair) => pair,
            Err(error) => {
                let file = if *kind == "Cargo" {
                    "Cargo.toml"
                } else {
                    "package.json"
                };
                errors.push(Issue {
                    path: RelPath::from_unix_str(base).ok().and_then(|dir| {
                        Some(dir.join(RelPath::from_unix_str(file).ok()?).into_arc())
                    }),
                    message: format!("{kind} {base}: {error}"),
                });
                continue;
            }
        };
        let mut group = Vec::new();
        for ((other, dir), manifest) in &manifests {
            if other != kind {
                continue;
            }
            let Some(relative) = dir.strip_prefix(base).and_then(|tail| {
                if base.is_empty() {
                    Some(tail)
                } else {
                    tail.strip_prefix('/')
                }
            }) else {
                continue;
            };
            if relative.is_empty() || !members.is_match(relative) || exclude.is_match(relative) {
                continue;
            }
            let name = if *kind == "Gradle" {
                format!(":{}", relative.replace('/', ":"))
            } else {
                manifest.name.clone()
            };
            group.push((dir, name, manifest));
        }
        let names: BTreeMap<_, _> = group
            .iter()
            .map(|(dir, name, _)| (name.as_str(), *dir))
            .collect();
        for (dir, name, manifest) in &group {
            let Ok(path) = RelPath::from_unix_str(dir) else {
                continue;
            };
            let module = modules.entry(*dir).or_insert_with(|| Module {
                members: vec![],
                path: path.into_arc(),
                labels: BTreeSet::new(),
                links: BTreeSet::new(),
            });
            module.members.push(Member {
                kind,
                base: base.clone(),
                name: name.clone(),
                version: manifest.version.clone(),
                files: manifest.files.clone(),
            });
            module.labels.insert(format!("{kind} {name}"));
            for dependency in &manifest.dependencies {
                if let Some(target) = names.get(dependency.as_str())
                    && target != dir
                {
                    module.links.insert((*target).clone());
                }
            }
        }
    }
    (modules.into_values().collect(), errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_graph() -> Result<()> {
        let root = std::env::temp_dir().join(format!("ferron-modules-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let mut files = vec![];
            for (file, text) in [
                (
                    "package.json",
                    r#"{"workspaces":{"packages":["web/*","!web/skip"]}}"#,
                ),
                (
                    "web/app/package.json",
                    r#"{"name":"app","dependencies":{"@demo/lib":"*"}} "#,
                ),
                ("web/lib/package.json", r#"{"name":"@demo/lib"}"#),
                ("web/skip/package.json", "{}"),
                (
                    "rust/Cargo.toml",
                    "[workspace]\nmembers=['*']\nexclude=['skip']",
                ),
                (
                    "rust/app/Cargo.toml",
                    "[package]\nname='app'\n[dependencies]\nother={package='lib',path='../lib'}",
                ),
                ("rust/lib/Cargo.toml", "[package]\nname='lib'"),
                ("rust/skip/Cargo.toml", ""),
                (
                    "pom.xml",
                    "<project><modules><module>java/app</module><module>java/lib</module></modules></project>",
                ),
                (
                    "java/app/pom.xml",
                    "<project><artifactId>app</artifactId><dependencies><dependency><groupId>demo</groupId><artifactId>lib</artifactId></dependency></dependencies></project>",
                ),
                (
                    "java/lib/pom.xml",
                    "<project><parent><groupId>demo</groupId></parent><artifactId>lib</artifactId></project>",
                ),
                (
                    "settings.gradle.kts",
                    "include(\n\":jvm:app\",\":jvm:lib\")",
                ),
                (
                    "jvm/app/build.gradle.kts",
                    "implementation(project(\":jvm:lib\"))",
                ),
                ("jvm/lib/build.gradle", ""),
                ("broken/package.json", "{"),
            ] {
                let absolute = root.join(file);
                std::fs::create_dir_all(absolute.parent().context("missing parent")?)?;
                std::fs::write(absolute, text)?;
                files.push(RelPath::from_unix_str(file)?.into_arc());
            }
            let (modules, errors) = discover(&root, files.into_iter());
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(modules.len(), 8);
            for group in ["web", "rust", "java", "jvm"] {
                let app = modules
                    .iter()
                    .find(|module| module.path.as_unix_str() == format!("{group}/app"))
                    .context("Missing app")?;
                assert_eq!(app.links, BTreeSet::from([format!("{group}/lib")]));
                let target = format!("{group}/lib");
                let target = RelPath::from_unix_str(&target)?;
                assert!(prepare(&root, &modules, target, &app.path).is_err());
                let change = prepare(&root, &modules, &app.path, target)?;
                assert_eq!(
                    std::fs::read_to_string(root.join(change.path.as_std_path()))?,
                    change.original
                );
                assert_ne!(change.updated, change.original);
            }
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn sdk_locations() {
        let root = Path::new("workspace");
        for cwd in ["app", "$ZED_WORKTREE_ROOT/app", "${ZED_WORKTREE_ROOT}/app"] {
            assert_eq!(
                super::super::sdk::working_directory(root, Some(cwd)),
                root.join("app")
            );
        }
        assert_eq!(
            super::super::sdk::working_directory(root, Some("../other")),
            root
        );
    }
}
