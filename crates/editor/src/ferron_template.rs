use super::*;
use std::collections::BTreeMap;

fn variable(input: &str) -> Option<(&str, &str, &str)> {
    let (spec, rest) = input.strip_prefix('$')?.split_once('$')?;
    let (name, kind) = spec.split_once(':').unwrap_or((spec, "any"));
    (!name.is_empty()
        && name.chars().all(|c| c == '_' || c.is_alphanumeric())
        && matches!(kind, "any" | "identifier" | "number" | "string" | "call"))
    .then_some((name, kind, rest))
}

fn accepts(constraint: &str, kind: &str) -> bool {
    match constraint {
        "any" => true,
        "identifier" => matches!(
            kind,
            "identifier"
                | "field_identifier"
                | "simple_identifier"
                | "type_identifier"
                | "property_identifier"
        ),
        "number" => matches!(
            kind,
            "integer_literal"
                | "float_literal"
                | "integer"
                | "float"
                | "number"
                | "decimal_integer_literal"
                | "decimal_floating_point_literal"
                | "int_literal"
                | "real_literal"
        ),
        "string" => matches!(
            kind,
            "string_literal"
                | "raw_string_literal"
                | "string"
                | "interpreted_string_literal"
                | "line_string_literal"
        ),
        "call" => matches!(
            kind,
            "call_expression"
                | "call"
                | "method_invocation"
                | "method_call_expression"
                | "function_call"
        ),
        _ => false,
    }
}

fn expand(input: &str, captures: &BTreeMap<&str, String>, invalid: &str) -> Result<String> {
    let mut output = String::new();
    let mut rest = input;
    while let Some((prefix, tail)) = rest.split_once('$') {
        output.push_str(prefix);
        if let Some(next) = tail.strip_prefix('$') {
            output.push('$');
            rest = next;
        } else {
            let (name, next) = tail.split_once('$').context(invalid.to_owned())?;
            output.push_str(captures.get(name).context(invalid.to_owned())?);
            rest = next;
        }
    }
    output.push_str(rest);
    Ok(output)
}

fn consume<'a>(
    node: language::Node<'_>,
    buffer: &language::BufferSnapshot,
    pattern: &mut &'a str,
    captures: &mut BTreeMap<&'a str, String>,
    depth: usize,
) -> bool {
    if depth > 64 || node.is_missing() || node.is_error() {
        return false;
    }
    *pattern = pattern.trim_start();
    if node.is_named()
        && depth > 0
        && let Some((name, constraint, rest)) = variable(pattern)
    {
        if !accepts(constraint, node.kind()) {
            return false;
        }
        let value: String = buffer.text_for_range(node.byte_range()).collect();
        if let Some(previous) = captures.get(name) {
            if previous != &value {
                return false;
            }
        } else {
            captures.insert(name, value);
        }
        *pattern = rest;
        return true;
    }
    if node.child_count() == 0 || node.kind().contains("string") || node.kind().contains("comment")
    {
        let text: String = buffer.text_for_range(node.byte_range()).collect();
        if let Some(rest) = pattern.strip_prefix(&text) {
            *pattern = rest;
            return true;
        }
        return false;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .all(|child| consume(child, buffer, pattern, captures, depth + 1))
}

fn validate<'a>(
    pattern: &'a str,
    replacement: Option<&str>,
    invalid: &str,
) -> Result<BTreeMap<&'a str, String>> {
    let mut variables = BTreeMap::new();
    let mut rest = pattern;
    while let Some(index) = rest.find('$') {
        let (name, _, next) = variable(&rest[index..]).context(invalid.to_owned())?;
        variables.insert(name, String::new());
        rest = next;
    }
    anyhow::ensure!(
        !pattern.trim().is_empty()
            && !variables.is_empty()
            && variable(pattern.trim()).is_none_or(|(_, _, tail)| !tail.is_empty()),
        "{invalid}"
    );
    expand(replacement.unwrap_or_default(), &variables, invalid)?;
    Ok(variables)
}

impl Editor {
    pub fn valid_code_template(pattern: &str, replacement: Option<&str>) -> bool {
        validate(pattern, replacement, "Invalid template").is_ok()
    }
}

pub(super) fn edits(
    snapshot: &MultiBufferSnapshot,
    matches: &[Range<Anchor>],
    pattern: &str,
    replacement: Option<&str>,
    invalid: &str,
) -> Result<Vec<(Range<Anchor>, Arc<str>)>> {
    let variables = validate(pattern, replacement, invalid)?;
    let mut edits = Vec::new();
    let mut previous = None;
    for hit in matches {
        let Some((buffer, offset)) = snapshot.point_to_buffer_offset(hit.start) else {
            continue;
        };
        let Some(length) = hit
            .end
            .to_offset(snapshot)
            .0
            .checked_sub(hit.start.to_offset(snapshot).0)
        else {
            continue;
        };
        if length == 0 {
            continue;
        }
        let bytes = offset.0..offset.0 + length;
        let Some(root) = buffer.syntax_ancestor(bytes.clone()) else {
            continue;
        };
        let mut candidate = root.descendant_for_byte_range(bytes.start, bytes.end);
        while let Some(node) = candidate {
            candidate = node.parent();
            if node.end_byte() - node.start_byte() > 65536 || node.parent().is_none() {
                break;
            }
            if !node.is_named() || node.has_error() {
                continue;
            }
            let mut remaining = pattern;
            let mut captures = BTreeMap::new();
            if !consume(node, buffer, &mut remaining, &mut captures, 0)
                || !remaining.trim().is_empty()
                || captures.len() != variables.len()
            {
                continue;
            }
            let Some(range) = snapshot.buffer_anchor_range_to_anchor_range(
                buffer.anchor_after(node.start_byte())..buffer.anchor_before(node.end_byte()),
            ) else {
                break;
            };
            let offsets = range.start.to_offset(snapshot)..range.end.to_offset(snapshot);
            if previous.as_ref() == Some(&offsets) {
                break;
            }
            anyhow::ensure!(
                previous
                    .as_ref()
                    .is_none_or(
                        |last: &Range<multi_buffer::MultiBufferOffset>| last.end <= offsets.start
                    ),
                "{invalid}"
            );
            previous = Some(offsets);
            edits.push((
                range,
                Arc::from(expand(replacement.unwrap_or_default(), &captures, invalid)?),
            ));
            break;
        }
    }
    Ok(edits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    async fn match_and_reorder_rust_arguments(cx: &mut TestAppContext) {
        crate::editor_tests::init_test(cx, |_| {});
        let source = r#"fn run() {
            pair(α, nested(a, b));
            pair(β, β);
            pair(a,b,c);
            // pair(a,b)
            let label = "pair(a,b)";
            pair(pair(a,b), c);
            pair("hello", 42);
        }"#;
        let buffer =
            cx.new(|cx| Buffer::local(source, cx).with_language(language::rust_lang(), cx));
        let multi = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
        cx.run_until_parked();
        let snapshot = multi.read_with(cx, |multi, cx| multi.snapshot(cx));
        let hits: Vec<_> = source
            .match_indices("pair")
            .map(|(index, _)| {
                snapshot.anchor_after(MultiBufferOffset(index))
                    ..snapshot.anchor_before(MultiBufferOffset(index + 4))
            })
            .collect();
        let run = |pattern: &str, replacement: &str| {
            edits(&snapshot, &hits, pattern, Some(replacement), "invalid")
        };
        assert!(!Editor::valid_code_template("pair($x:unknown$, $x$)", None));
        assert!(!Editor::valid_code_template(
            "pair($x:number$, $x$)",
            Some("$y$")
        ));
        let literals = run("pair($s:string$, $n:number$)", "$n$").expect("literal constraints");
        assert_eq!(literals.len(), 1);
        assert_eq!(literals.first().map(|(_, text)| text.as_ref()), Some("42"));
        let nested = run("pair($name:identifier$, $inner:call$)", "$inner$").expect("nested call");
        assert_eq!(nested.len(), 1);
        assert_eq!(
            nested.first().map(|(_, text)| text.as_ref()),
            Some("nested(a, b)")
        );
        let equal = run("pair($x$, $x$)", "$x$").expect("valid repeated variable");
        assert_eq!(equal.len(), 1);
        assert_eq!(equal.first().map(|(_, text)| text.as_ref()), Some("β"));
        assert!(run("pair($a$, $b$)", "$unknown$").is_err());
        assert!(run("pair($a$, $b$)", "$b$").is_err());
        let reordered = edits(
            &snapshot,
            hits.get(..5).expect("first five hits"),
            "pair($a$, $b$)",
            Some("swap($b$, $a$)"),
            "invalid",
        )
        .expect("valid pattern");
        assert_eq!(reordered.len(), 2);
        assert_eq!(
            reordered.first().map(|(_, text)| text.as_ref()),
            Some("swap(nested(a, b), α)")
        );
    }
}
