use super::{Member, Module, parse};
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};
use util::rel_path::RelPath;

const UNSUPPORTED: &str = "Unsupported dependency declaration";
const STALE: &str = "Manifest changed. Try again.";

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ferron_run) struct Change {
    pub path: Arc<RelPath>,
    pub original: String,
    pub updated: String,
    pub target: Arc<RelPath>,
}

pub(in crate::ferron_run) fn ancestors(graph: &[Module], source: &str) -> BTreeSet<String> {
    let mut incoming: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for module in graph {
        for dependency in &module.links {
            incoming
                .entry(dependency)
                .or_default()
                .push(module.path.as_unix_str());
        }
    }
    let mut seen = BTreeSet::new();
    let mut pending = vec![source];
    while let Some(node) = pending.pop() {
        if let Some(parents) = incoming.get(node) {
            for parent in parents {
                if seen.insert((*parent).to_string()) {
                    pending.push(*parent)
                }
            }
        }
    }
    seen
}

fn npm(original: &str, name: &str, remove: bool) -> Result<String> {
    let mut expected: serde_json::Value = serde_json::from_str(original)?;
    let object = expected.as_object_mut().context(UNSUPPORTED)?;
    let mut keys = [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ]
    .into_iter()
    .filter(|key| {
        object
            .get(*key)
            .is_some_and(|table| table.get(name).is_some())
    });
    let existing = keys.next();
    ensure!(
        keys.next().is_none() && existing.is_some() == remove,
        UNSUPPORTED
    );
    let section = existing.unwrap_or("dependencies");
    let table = object
        .entry(section)
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context(UNSUPPORTED)?;
    let version = serde_json::json!("*");
    if remove {
        table.remove(name);
    } else {
        table.insert(name.to_owned(), version.clone());
    }
    let (range, replacement) = settings::replace_value_in_json_text(
        original,
        &[section, name],
        settings::infer_json_indent_size(original),
        (!remove).then_some(&version),
        None,
    );
    let mut result = original.to_string();
    result.replace_range(range, &replacement);
    ensure!(
        serde_json::from_str::<serde_json::Value>(&result)? == expected,
        UNSUPPORTED
    );
    Ok(result)
}

fn cargo(
    original: &str,
    source: &RelPath,
    target: &RelPath,
    name: &str,
    remove: bool,
) -> Result<String> {
    let mut document = original.parse::<toml_edit::DocumentMut>()?;
    if remove {
        let mut matches = vec![];
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(table) = document.get(section).and_then(|item| item.as_table_like()) {
                for (key, value) in table.iter() {
                    if value
                        .get("package")
                        .and_then(|item| item.as_str())
                        .unwrap_or(key)
                        == name
                        && (value.get("path").is_some()
                            || value.get("workspace").and_then(|item| item.as_bool()) == Some(true))
                    {
                        matches.push((section, key.to_string()));
                    }
                }
            }
        }
        let [(section, key)] = matches.as_slice() else {
            bail!(UNSUPPORTED)
        };
        document
            .get_mut(section)
            .and_then(|item| item.as_table_like_mut())
            .and_then(|table| table.remove(key))
            .context(UNSUPPORTED)?;
    } else {
        let mut from = source.as_unix_str().split('/').peekable();
        let mut to = target.as_unix_str().split('/').peekable();
        while from.peek().is_some() && from.peek() == to.peek() {
            from.next();
            to.next();
        }
        let relative = from.map(|_| "..").chain(to).collect::<Vec<_>>().join("/");
        let mut spec = toml_edit::InlineTable::new();
        spec.insert("path", relative.into());
        if !document.contains_key("dependencies") {
            document.insert(
                "dependencies",
                toml_edit::Item::Table(toml_edit::Table::new()),
            );
        }
        let table = document
            .get_mut("dependencies")
            .and_then(|item| item.as_table_like_mut())
            .context(UNSUPPORTED)?;
        ensure!(!table.contains_key(name), UNSUPPORTED);
        table.insert(name, toml_edit::value(spec));
    }
    Ok(document.to_string())
}

fn gradle(original: &str, name: &str, remove: bool) -> Result<String> {
    ensure!(
        name.starts_with(':')
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b":._-".contains(&c))
            && !original.contains("/*")
            && !original.contains("\"\"\"")
            && !original.contains("'''"),
        UNSUPPORTED
    );
    if !remove {
        return Ok(format!(
            "{}\ndependencies {{\n    implementation(project(\"{name}\"))\n}}\n",
            original.trim_end_matches(['\r', '\n'])
        ));
    }
    let declaration = regex::Regex::new(&format!(
        r#"(?m)^[ \t]*(?:implementation|api|compileOnly|runtimeOnly|testImplementation|testRuntimeOnly)[ \t]*(?:\([ \t]*project\([ \t]*["']{0}["'][ \t]*\)[ \t]*\)|project\([ \t]*["']{0}["'][ \t]*\))[ \t]*;?[ \t]*\r?$"#,
        regex::escape(name)
    ))?;
    let mut found = declaration.find_iter(original);
    let range = found.next().context(UNSUPPORTED)?.range();
    ensure!(found.next().is_none(), UNSUPPORTED);
    let mut text = original.to_owned();
    text.replace_range(range, "");
    Ok(text)
}

fn rewrite(
    original: &str,
    file: &str,
    source: &RelPath,
    target: &RelPath,
    member: &Member,
    remove: bool,
) -> Result<String> {
    let name = member.name.as_str();
    let mut before = parse(file, original)?.dependencies;
    ensure!(before.contains(name) == remove, STALE);
    let updated = match file {
        "package.json" => npm(original, name, remove)?,
        "Cargo.toml" => cargo(original, source, target, name, remove)?,
        "pom.xml" => {
            ensure!(
                remove
                    || (!member.version.is_empty()
                        && member
                            .version
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))),
                UNSUPPORTED
            );
            super::super::packages::edit_module_pom(original.into(), name, &member.version, remove)?
        }
        "build.gradle" | "build.gradle.kts" => gradle(original, name, remove)?,
        _ => bail!(UNSUPPORTED),
    };
    let updated = if original.contains("\r\n") {
        updated.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        updated
    };
    if remove {
        before.remove(name);
    } else {
        before.insert(name.into());
    }
    ensure!(parse(file, &updated)?.dependencies == before, UNSUPPORTED);
    Ok(updated)
}

pub(in crate::ferron_run) fn prepare(
    root: &Path,
    graph: &[Module],
    source: &RelPath,
    target: &RelPath,
) -> Result<Change> {
    let module = graph
        .iter()
        .find(|module| module.path.as_ref() == source)
        .context(STALE)?;
    let destination = graph
        .iter()
        .find(|module| module.path.as_ref() == target)
        .context(STALE)?;
    ensure!(module.compatible(destination), UNSUPPORTED);
    let [origin] = module.members.as_slice() else {
        bail!(UNSUPPORTED)
    };
    let [member] = destination.members.as_slice() else {
        bail!(UNSUPPORTED)
    };
    let [file] = origin.files.as_slice() else {
        bail!(UNSUPPORTED)
    };
    ensure!(
        graph
            .iter()
            .flat_map(|node| &node.members)
            .filter(|item| item.kind == member.kind
                && item.base == member.base
                && item.name == member.name)
            .count()
            == 1,
        UNSUPPORTED
    );
    let remove = module.links.contains(target.as_unix_str());
    ensure!(
        remove || !ancestors(graph, source.as_unix_str()).contains(target.as_unix_str()),
        "Dependency cycle"
    );
    let path = source.join(RelPath::from_unix_str(file)?).into_arc();
    let absolute = root.join(path.as_std_path());
    let meta = absolute.symlink_metadata()?;
    ensure!(
        meta.is_file()
            && meta.len() <= 2 * 1024 * 1024
            && absolute.canonicalize()? == root.canonicalize()?.join(path.as_std_path()),
        UNSUPPORTED
    );
    let original = std::fs::read_to_string(absolute)?;
    let updated = rewrite(&original, file, source, target, member, remove)?;
    Ok(Change {
        path,
        original,
        updated,
        target: target.into_arc(),
    })
}

impl Module {
    pub(in crate::ferron_run) fn compatible(&self, other: &Self) -> bool {
        let ([from], [to]) = (self.members.as_slice(), other.members.as_slice()) else {
            return false;
        };
        self.path != other.path
            && from.kind == to.kind
            && from.base == to.base
            && !to.name.is_empty()
            && from.files.len() == 1
            && to.files.len() == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_round_trips() -> Result<()> {
        let source = RelPath::from_unix_str("apps/app")?;
        let target = RelPath::from_unix_str("libs/core")?;
        for (file, original, name) in [
            (
                "package.json",
                r#"{"name":"app","scripts":{"x":"echo hello"}}"#,
                "@demo/core",
            ),
            (
                "package.json",
                r#"{"name":"app","dependencies":{"other":"1.0"}}"#,
                "core",
            ),
            ("Cargo.toml", "[package]\nname='app'\n# keep\n", "core"),
            (
                "pom.xml",
                "<project><artifactId>app</artifactId></project>",
                "org.demo:core",
            ),
            ("build.gradle.kts", "plugins { java }\n", ":libs:core"),
            ("build.gradle", "plugins { id 'java' }\r\n", ":libs:core"),
        ] {
            let member = Member {
                kind: "",
                base: String::new(),
                files: vec![],
                name: name.into(),
                version: "1.2.0".into(),
            };
            let updated = rewrite(original, file, source, target, &member, false)
                .with_context(|| format!("adding to {file}"))?;
            assert!(updated.contains(name.split(':').next_back().context("missing name")?));
            if file == "Cargo.toml" {
                assert!(updated.contains("../../libs/core") && updated.contains("# keep"));
            }
            let removed = rewrite(&updated, file, source, target, &member, true)
                .with_context(|| format!("removing from {file}"))?;
            assert_eq!(
                parse(file, &removed)?.dependencies,
                parse(file, original)?.dependencies
            );
            assert!(rewrite(&updated, file, source, target, &member, false).is_err());
        }
        Ok(())
    }
    #[test]
    fn detects_transitive_cycles() -> Result<()> {
        let mut graph = Vec::new();
        for (name, edges) in [
            ("a", vec!["b"]),
            ("b", vec!["c"]),
            ("c", vec![]),
            ("d", vec![]),
        ] {
            graph.push(Module {
                path: RelPath::from_unix_str(name)?.into_arc(),
                links: edges.into_iter().map(String::from).collect(),
                labels: Default::default(),
                members: vec![],
            });
        }
        assert_eq!(
            ancestors(&graph, "c"),
            BTreeSet::from(["a".into(), "b".into()])
        );
        graph
            .get_mut(2)
            .context("missing node")?
            .links
            .insert("a".into());
        assert!(ancestors(&graph, "a").contains("a"));
        assert!(ancestors(&graph, "d").is_empty());
        Ok(())
    }
}
