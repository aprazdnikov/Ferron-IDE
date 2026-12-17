use super::{model, runner::Message};
use anyhow::{Context as _, Result, ensure};
use futures::{SinkExt, channel::mpsc::Sender};
use std::{collections::BTreeMap, fs, path::Path, time::SystemTime};

fn read(root: &Path, file: &Path) -> Result<String> {
    ensure!(
        file.canonicalize()?.starts_with(root.canonicalize()?)
            && file.metadata()?.len() < 32 * 1024 * 1024,
        "Unsupported report"
    );
    Ok(fs::read_to_string(file)?)
}
pub(super) async fn junit(
    root: &Path,
    started: SystemTime,
    mut sender: Sender<Message>,
) -> Result<()> {
    for dir in ["target/surefire-reports", "build/test-results/test"] {
        let dir = root.join(dir);
        if !dir.is_dir() {
            continue;
        }
        for file in fs::read_dir(dir)? {
            let file = file?;
            if !file.file_name().to_string_lossy().starts_with("TEST-")
                || file.path().extension().is_none_or(|e| e != "xml")
                || file.metadata()?.modified()? < started
            {
                continue;
            }
            let xml = read(root, &file.path())?;
            let document = roxmltree::Document::parse(&xml)?;
            let cases = document.descendants().filter(|case| {
                case.has_tag_name("testcase")
                    && case.attribute("classname").is_some()
                    && !case.children().any(|child| child.has_tag_name("skipped"))
            });
            for ((name, failed), case) in model::junit(&xml)?.into_iter().zip(cases) {
                let seconds = case
                    .attribute("time")
                    .and_then(|value| value.parse::<f64>().ok())
                    .map(|seconds| format!("{seconds:.3} s"))
                    .unwrap_or_default();
                let class = case.attribute("classname").unwrap_or_default();
                let source = class
                    .split('$')
                    .next()
                    .unwrap_or_default()
                    .replace('.', "/");
                let failure = case
                    .children()
                    .find(|child| child.has_tag_name("error") || child.has_tag_name("failure"));
                let display = case.attribute("name").unwrap_or_default();
                let frame = failure
                    .and_then(|failure| failure.text())
                    .and_then(|trace| {
                        // Helpers in the test class precede the test method in a JVM stack.
                        trace
                            .lines()
                            .take_while(|line| !line.trim_start().starts_with("Caused by:"))
                            .filter_map(|line| {
                                let call = line.trim().strip_prefix("at ")?.split_once('(')?.0;
                                let (owner, method) = call.rsplit_once('.')?;
                                if owner.rsplit('/').next()? != class {
                                    return None;
                                }
                                model::method_name(method)
                            })
                            .last()
                    });
                let method = frame.or_else(|| model::method_name(display));
                let name = match frame {
                    Some(method) if model::method_name(display) != Some(method) => {
                        format!("{class}#{method}[{display}]")
                    }
                    _ => name,
                };
                let location = ["java", "kt"].iter().find_map(|extension| {
                    let language = if *extension == "kt" { "kotlin" } else { "java" };
                    let file = format!("src/test/{language}/{source}.{extension}");
                    let text = read(root, &root.join(&file)).ok()?;
                    let method = method?;
                    let row = text
                        .lines()
                        .position(|line| line.contains(&format!(" {method}(")))?;
                    Some(model::Location {
                        file,
                        row: row as u32,
                        column: 0,
                    })
                });
                sender
                    .send(Message::TestDetail(name.clone(), seconds, location))
                    .await?;
                if let Some(reason) = failure
                    .and_then(|failure| failure.attribute("message"))
                    .and_then(|message| message.lines().next())
                {
                    sender
                        .send(Message::Line(format!(
                            "error: {name}  {}",
                            reason.chars().take(500).collect::<String>()
                        )))
                        .await?;
                }
                sender
                    .send(Message::Line(format!(
                        "test {name} ... {}",
                        if failed { "FAILED" } else { "ok" }
                    )))
                    .await?;
            }
        }
    }
    Ok(())
}

type CoverageFiles = BTreeMap<String, (bool, BTreeMap<u32, bool>)>;

fn merged_coverage(root: &Path) -> Result<CoverageFiles> {
    let root = root.canonicalize()?;
    let mut files = CoverageFiles::new();
    for report in [
        "lcov.info",
        "coverage/lcov.info",
        "target/site/jacoco/jacoco.xml",
        "target/site/jacoco-aggregate/jacoco.xml",
        "build/reports/jacoco/testCodeCoverageReport/testCodeCoverageReport.xml",
        "build/reports/jacoco/test/jacocoTestReport.xml",
    ] {
        let file = root.join(report);
        if !file.is_file() {
            continue;
        }
        let time = file.metadata()?.modified()?;
        let mut sources = BTreeMap::new();
        for (name, row, hit) in model::coverage(&read(&root, &file)?)? {
            ensure!(row > 0, "Invalid line");
            sources
                .entry(name)
                .or_insert_with(Vec::new)
                .push((row, hit));
        }
        for (name, lines) in sources {
            let Some(path) = ["", "src/main/java", "src/main/kotlin"]
                .iter()
                .map(|dir| root.join(dir).join(&name))
                .find(|path| path.is_file())
            else {
                continue;
            };
            let path = path.canonicalize()?;
            let Ok(relative) = path.strip_prefix(&root) else {
                continue;
            };
            let stale = path.metadata()?.modified()? > time;
            let (previous_stale, rows) = files
                .entry(relative.display().to_string())
                .or_insert_with(|| (stale, BTreeMap::new()));
            if stale && !*previous_stale {
                continue;
            }
            if !stale && *previous_stale {
                rows.clear();
                *previous_stale = false;
            }
            for (row, hit) in lines {
                *rows.entry(row).or_default() |= hit;
            }
        }
    }
    ensure!(!files.is_empty(), "No report found");
    Ok(files)
}

pub(super) async fn coverage(root: &Path, mut sender: Sender<Message>) -> Result<()> {
    let files = merged_coverage(root)?;
    for (path_name, (stale, rows)) in files {
        let hits = rows.values().filter(|hit| **hit).count();
        sender
            .send(Message::Coverage(
                path_name.replace('\\', "/"),
                hits,
                rows.iter().map(|(&line, &hit)| (line, hit)).collect(),
                stale,
            ))
            .await?;
        if stale {
            sender.send(Message::Line("Stale report".into())).await?;
            continue;
        }
        for (row, hit) in rows {
            sender
                .send(Message::Line(format!(
                    "{path_name}:{row}:1  {}",
                    if hit { "✓" } else { "✗" }
                )))
                .await?;
        }
    }

    Ok(())
}

fn catalog_entry(catalog: &toml::Value, library: &toml::Value) -> Result<(String, String)> {
    if let Some(short) = library.as_str() {
        let (module, version) = short.rsplit_once(':').context("Invalid library")?;
        return Ok((module.into(), version.into()));
    }
    let module = match library.get("module").and_then(toml::Value::as_str) {
        Some(module) => module.to_owned(),
        None => {
            let field = |key| {
                library
                    .get(key)
                    .and_then(toml::Value::as_str)
                    .context("Invalid library")
            };
            format!("{}:{}", field("group")?, field("name")?)
        }
    };
    let Some(mut version) = library.get("version") else {
        return Ok((module, String::new()));
    };
    if let Some(reference) = version.get("ref").and_then(toml::Value::as_str) {
        version = catalog
            .get("versions")
            .and_then(|versions| versions.get(reference))
            .context("Unknown version reference")?;
    }
    Ok((
        module,
        version
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| version.to_string()),
    ))
}

pub(super) async fn declarations(
    root: &Path,
    workspace: &Path,
    system: model::System,
    mut sender: Sender<Message>,
) -> Result<()> {
    match system {
        model::System::Gradle => {
            let file = root.join("gradle/libs.versions.toml");
            if file.is_file() {
                let catalog: toml::Value = toml::from_str(&read(root, &file)?)?;
                if let Some(libraries) = catalog.get("libraries").and_then(toml::Value::as_table) {
                    for (alias, library) in libraries {
                        let (module, version) = catalog_entry(&catalog, library)?;
                        sender
                            .send(Message::Line(format!("libs.{alias}  {module}  {version}")))
                            .await?;
                    }
                }
            }
        }
        model::System::Maven => {
            let mut file = root.join("pom.xml");
            let mut visited = std::collections::BTreeSet::new();
            let mut properties = BTreeMap::new();
            let workspace = workspace.canonicalize()?;
            loop {
                let canonical = file.canonicalize()?;
                if !canonical.starts_with(&workspace) {
                    break;
                }
                ensure!(
                    visited.len() < 32 && visited.insert(canonical.clone()),
                    "Invalid Maven parent chain"
                );
                let source = read(&workspace, &canonical)?;
                let document = roxmltree::Document::parse(&source)?;
                let project = document.root_element();
                if let Some(values) = project
                    .children()
                    .find(|node| node.has_tag_name("properties"))
                {
                    for value in values.children().filter(|node| node.is_element()) {
                        properties
                            .entry(value.tag_name().name().to_owned())
                            .or_insert_with(|| value.text().unwrap_or_default().trim().to_owned());
                    }
                }
                for dependency in document.descendants().filter(|node| {
                    node.has_tag_name("dependency")
                        && node
                            .ancestors()
                            .any(|parent| parent.has_tag_name("dependencyManagement"))
                }) {
                    let value = |name: &str| {
                        dependency
                            .children()
                            .find(|child| child.has_tag_name(name))
                            .and_then(|child| child.text())
                            .unwrap_or_default()
                            .trim()
                    };
                    if value("scope") == "import" && value("type") == "pom" {
                        sender
                            .send(Message::Line(format!(
                                "BOM  {}:{}:{}",
                                value("groupId"),
                                value("artifactId"),
                                value("version")
                                    .strip_prefix("${")
                                    .and_then(|key| key.strip_suffix('}'))
                                    .and_then(|key| properties.get(key))
                                    .map(String::as_str)
                                    .unwrap_or_else(|| value("version"))
                            )))
                            .await?;
                    }
                }
                let Some(parent) = project.children().find(|node| node.has_tag_name("parent"))
                else {
                    break;
                };
                let relative = parent
                    .children()
                    .find(|node| node.has_tag_name("relativePath"))
                    .map(|node| node.text().unwrap_or_default().trim())
                    .unwrap_or("../pom.xml");
                if relative.is_empty() || Path::new(relative).is_absolute() {
                    break;
                }
                file = canonical
                    .parent()
                    .context("Missing Maven directory")?
                    .join(relative);
                if file.is_dir() {
                    file.push("pom.xml");
                }
                if !file.is_file() {
                    break;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[test]
fn merge_reports_by_source_and_line() -> Result<()> {
    let root = std::env::temp_dir().join(format!("ferron-merge-{}", std::process::id()));
    fs::create_dir(&root)?;
    let result = (|| {
        fs::create_dir_all(root.join("src/main/java/a"))?;
        fs::create_dir_all(root.join("target/site/jacoco"))?;
        fs::write(root.join("src/main/java/a/A.java"), "class A {\n int x;\n}")?;
        fs::write(
            root.join("lcov.info"),
            "SF:src/main/java/a/A.java\nDA:1,0\nDA:2,0\nend_of_record",
        )?;
        fs::write(
            root.join("target/site/jacoco/jacoco.xml"),
            r#"<report><package name="a"><sourcefile name="A.java"><line nr="1" ci="1"/><line nr="3" ci="1"/></sourcefile></package></report>"#,
        )?;
        let files = merged_coverage(&root)?;
        ensure!(
            files.len() == 1
                && files.values().next()
                    == Some(&(false, BTreeMap::from([(1, true), (2, false), (3, true)]))),
            "{files:?}"
        );
        anyhow::Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn aggregate_preserves_same_named_files_across_modules() -> Result<()> {
    use std::fmt::Write as _;
    let root = std::env::temp_dir().join(format!("ferron-aggregate-{}", std::process::id()));
    fs::create_dir(&root)?;
    let result = (|| {
        let directory = root.join("target/site/jacoco-aggregate");
        fs::create_dir_all(&directory)?;
        let mut xml = String::from("<report>");
        for (module, count) in [("app", 1), ("lib", 0)] {
            let folder = root.join(module).join("src/main/kotlin/a");
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("Example.kt"), "\n".repeat(6000))?;
            write!(
                xml,
                r#"<group name="{module}"><package name="a"><sourcefile name="Example.kt">"#
            )?;
            for row in 1..=6000 {
                write!(xml, r#"<line nr="{row}" ci="{count}"/>"#)?;
            }
            xml.push_str("</sourcefile></package></group>");
        }
        xml.push_str("</report>");
        fs::write(directory.join("jacoco.xml"), xml)?;
        let files = merged_coverage(&root)?;
        ensure!(files.len() == 2, "Missing modules");
        for (file, (stale, rows)) in files {
            ensure!(
                !stale
                    && rows.len() == 6000
                    && rows.values().all(|&hit| hit == file.starts_with("app")),
                "Incorrect coverage for {file}"
            );
        }
        anyhow::Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}
