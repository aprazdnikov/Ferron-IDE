use super::{Operation, Provider, Request};
use anyhow::{Context as _, Result, ensure};
use std::ops::Range;

const UNSUPPORTED: &str = "Unsupported dependency declaration";

#[derive(Clone)]
pub(super) struct Edit {
    pub original: String,
    pub updated: String,
    pub preview: String,
}

struct Declaration {
    name: String,
    version: String,
    full: Range<usize>,
    value: Option<Range<usize>>,
}
struct Manifest {
    entries: Vec<Declaration>,
    insertion: usize,
    wrap: bool,
    indent: String,
    can_insert: bool,
}

pub(super) fn coordinate(name: &str) -> bool {
    name.split_once(':').is_some_and(|(group, artifact)| {
        [group, artifact].iter().all(|part| {
            !part.is_empty()
                && part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && !part.contains("..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
    })
}

fn indentation(text: &str, position: usize) -> String {
    text.get(..position)
        .and_then(|prefix| prefix.rsplit('\n').next())
        .filter(|prefix| prefix.trim().is_empty())
        .unwrap_or_default()
        .into()
}

fn maven(text: &str) -> Result<Manifest> {
    let doc = roxmltree::Document::parse(text)?;
    let root = doc.root_element();
    ensure!(
        root.tag_name().name() == "project"
            && !root
                .tag_name()
                .namespace()
                .is_some_and(|ns| root.lookup_prefix(ns).is_some()),
        UNSUPPORTED
    );
    let mut groups = root
        .children()
        .filter(|node| node.has_tag_name("dependencies"));
    let group = groups.next();
    ensure!(groups.next().is_none(), UNSUPPORTED);
    let parent = group.unwrap_or(root);
    let range = parent.range();
    let end = text
        .get(range.clone())
        .and_then(|part| part.rfind("</"))
        .context(UNSUPPORTED)?
        + range.start;
    ensure!(
        text.get(end..range.end)
            .is_some_and(|tag| tag.starts_with(&format!("</{}", parent.tag_name().name()))),
        UNSUPPORTED
    );
    let mut entries = Vec::new();
    let imports = root
        .children()
        .filter(|node| node.has_tag_name("dependencyManagement"))
        .flat_map(|node| node.children())
        .filter(|node| node.has_tag_name("dependencies"));
    for group in group.into_iter().chain(imports) {
        let managed = group.parent() != Some(root);
        for node in group
            .children()
            .filter(|child| child.has_tag_name("dependency"))
        {
            let field = |tag: &str| node.children().find(|child| child.has_tag_name(tag));
            if managed
                && !(field("scope").and_then(|node| node.text()).map(str::trim) == Some("import")
                    && field("type").and_then(|node| node.text()).map(str::trim) == Some("pom"))
            {
                continue;
            }
            let group = field("groupId")
                .and_then(|child| child.text())
                .context(UNSUPPORTED)?
                .trim();
            let artifact = field("artifactId")
                .and_then(|child| child.text())
                .context(UNSUPPORTED)?
                .trim();
            let version = field("version")
                .and_then(|child| child.first_child())
                .filter(|child| child.is_text() && child.next_sibling().is_none());
            entries.push(Declaration {
                name: format!("{group}:{artifact}"),
                version: version
                    .and_then(|child| child.text())
                    .unwrap_or("—")
                    .trim()
                    .into(),
                value: version.map(|child| child.range()),
                full: node.range(),
            });
        }
    }
    Ok(Manifest {
        entries,
        insertion: end,
        wrap: group.is_none(),
        can_insert: true,
        indent: indentation(text, end),
    })
}

fn gradle(text: &str) -> Result<Manifest> {
    let declaration = regex::Regex::new(
        r#"^\s*(?:implementation|api|compileOnly|runtimeOnly|testImplementation|testRuntimeOnly)\s*(?:\(\s*)?["']([a-zA-Z0-9_.\-]+:[a-zA-Z0-9_.\-]+):([^"']+)["']\s*\)?\s*;?\s*(?://.*)?$"#,
    )?;
    let mut entries = Vec::new();
    let mut depth = 0usize;
    let mut inside = false;
    let mut end = None;
    let mut offset = 0;
    let mut can_insert = true;
    let mut comment = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if comment || trimmed.starts_with("/*") {
            comment = !trimmed.ends_with("*/");
            offset += line.len();
            continue;
        }
        let code = line.split_once("//").map_or(line, |(code, _)| code).trim();
        ensure!(
            !code.contains("/*") && !code.contains("\"\"\""),
            UNSUPPORTED
        );
        if depth == 0
            && code.starts_with("dependencies")
            && !code
                .strip_prefix("dependencies")
                .is_some_and(|tail| tail.trim() == "{")
        {
            can_insert = false;
        }
        if depth == 0
            && code
                .strip_prefix("dependencies")
                .is_some_and(|tail| tail.trim() == "{")
        {
            ensure!(end.is_none(), UNSUPPORTED);
            inside = true;
        } else if inside && depth == 1 {
            if code == "}" {
                inside = false;
                end = Some(offset + line.find('}').context(UNSUPPORTED)?);
            } else if let Some(captures) = declaration.captures(line.trim_end()) {
                let name = captures.get(1).context(UNSUPPORTED)?;
                let version = captures.get(2).context(UNSUPPORTED)?;
                entries.push(Declaration {
                    name: name.as_str().into(),
                    version: version.as_str().into(),
                    full: offset
                        ..offset
                            + line
                                .split_once("//")
                                .map_or(line.len(), |(before, _)| before.len()),
                    value: Some(offset + version.start()..offset + version.end()),
                });
            } else if !code.is_empty() {
                can_insert = false;
            }
        }
        for character in code.chars() {
            match character {
                '{' => depth += 1,
                '}' => depth = depth.checked_sub(1).context(UNSUPPORTED)?,
                _ => {}
            }
        }
        offset += line.len();
    }
    ensure!(depth == 0 && !inside && !comment, UNSUPPORTED);
    let insertion = end.unwrap_or(text.len());
    Ok(Manifest {
        entries,
        insertion,
        wrap: end.is_none(),
        can_insert,
        indent: indentation(text, insertion),
    })
}

fn parse(provider: Provider, text: &str) -> Result<Manifest> {
    if provider == Provider::Catalog {
        use toml_edit::Item;
        let document = toml_edit::ImDocument::parse(text)?;
        let libraries = document
            .get("libraries")
            .and_then(Item::as_table_like)
            .context(UNSUPPORTED)?;
        let mut entries = Vec::new();
        for (_, library) in libraries.iter() {
            let field = |key| library.get(key).and_then(Item::as_str);
            let name = if let Some(module) = field("module") {
                module.to_owned()
            } else if let (Some(group), Some(name)) = (field("group"), field("name")) {
                format!("{group}:{name}")
            } else if let Some((name, version)) =
                library.as_str().and_then(|value| value.rsplit_once(':'))
            {
                entries.push(Declaration {
                    name: name.into(),
                    version: version.into(),
                    value: None,
                    full: library.span().context(UNSUPPORTED)?,
                });
                continue;
            } else {
                continue;
            };
            let mut item = library.get("version");
            let mut editable = true;
            if let Some(reference) = item
                .and_then(|value| value.get("ref"))
                .and_then(Item::as_str)
            {
                editable = ["libraries", "plugins"]
                    .into_iter()
                    .filter_map(|section| document.get(section)?.as_table_like())
                    .flat_map(|table| table.iter())
                    .filter(|(_, entry)| {
                        entry
                            .get("version")
                            .and_then(|value| value.get("ref"))
                            .and_then(Item::as_str)
                            == Some(reference)
                    })
                    .count()
                    == 1;
                item = document
                    .get("versions")
                    .and_then(|versions| versions.get(reference));
            }
            let version = item.and_then(Item::as_str).unwrap_or("—");
            let value = item
                .and_then(Item::span)
                .filter(|span| editable && span.len() == version.len() + 2)
                .map(|span| span.start + 1..span.end - 1);
            entries.push(Declaration {
                name,
                version: version.into(),
                value,
                full: library.span().context(UNSUPPORTED)?,
            });
        }
        return Ok(Manifest {
            entries,
            insertion: 0,
            wrap: false,
            indent: String::new(),
            can_insert: false,
        });
    }
    if provider == Provider::Maven {
        maven(text)
    } else {
        gradle(text)
    }
}

pub(super) fn list(provider: Provider, text: &str) -> Result<Vec<(String, String)>> {
    Ok(parse(provider, text)?
        .entries
        .into_iter()
        .map(|item| (item.name, item.version))
        .collect())
}

pub(super) fn edit(request: &Request, original: String) -> Result<Edit> {
    let provider = request.target.provider;
    let [name, version] = request.args.as_slice() else {
        anyhow::bail!(UNSUPPORTED)
    };
    edit_declaration(provider, request.operation, name, version, original, false)
}

pub(super) fn edit_declaration(
    provider: Provider,
    operation: Operation,
    name: &str,
    version: &str,
    original: String,
    module_link: bool,
) -> Result<Edit> {
    ensure!(
        provider != Provider::Catalog || operation == Operation::Update,
        UNSUPPORTED
    );
    ensure!(coordinate(name), "Invalid package name");
    let manifest = parse(provider, &original)?;
    let mut existing = manifest.entries.iter().filter(|entry| entry.name == name);
    let entry = existing.next();
    ensure!(existing.next().is_none(), UNSUPPORTED);
    if let Some(entry) = entry
        && !module_link
    {
        ensure!(
            entry.version.starts_with(|c: char| c.is_ascii_digit())
                && entry
                    .version
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
            UNSUPPORTED
        );
    }
    let newline = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let (range, replacement) = match operation {
        Operation::Install => {
            ensure!(entry.is_none(), "Dependency already exists");
            ensure!(manifest.can_insert, UNSUPPORTED);
            let indent = &manifest.indent;
            let dependency = if provider == Provider::Maven {
                let (group, artifact) = name.split_once(':').context(UNSUPPORTED)?;
                let prefix = if manifest.wrap {
                    format!("{indent}    ")
                } else {
                    indent.clone()
                };
                let item = format!(
                    "<dependency>\n{prefix}        <groupId>{group}</groupId>\n{prefix}        <artifactId>{artifact}</artifactId>\n{prefix}        <version>{version}</version>\n{prefix}    </dependency>"
                );
                if manifest.wrap {
                    format!(
                        "    <dependencies>\n{prefix}    {item}\n{prefix}</dependencies>\n{indent}"
                    )
                } else {
                    format!("    {item}\n{indent}")
                }
            } else {
                let item = format!("implementation(\"{name}:{version}\")");
                if manifest.wrap {
                    format!("\ndependencies {{\n    {item}\n}}\n")
                } else {
                    format!("    {item}\n{indent}")
                }
            };
            (
                manifest.insertion..manifest.insertion,
                dependency.replace('\n', newline),
            )
        }
        Operation::Update => {
            let entry = entry.context(UNSUPPORTED)?;
            (
                entry.value.clone().context(UNSUPPORTED)?,
                version.to_owned(),
            )
        }
        Operation::Remove => (entry.context(UNSUPPORTED)?.full.clone(), String::new()),
        _ => anyhow::bail!(UNSUPPORTED),
    };
    let previous = original.get(range.clone()).context(UNSUPPORTED)?;
    let preview = format!("{name}\n− {previous}\n+ {replacement}");
    let mut updated = original.clone();
    updated.replace_range(range, &replacement);
    let result = list(provider, &updated)?;
    ensure!(
        if operation == Operation::Remove {
            !result.iter().any(|(key, _)| key == name)
        } else {
            result
                .iter()
                .any(|(key, value)| key == name && value == version)
        },
        UNSUPPORTED
    );
    Ok(Edit {
        original,
        updated,
        preview,
    })
}
