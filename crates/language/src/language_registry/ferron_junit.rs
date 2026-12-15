use std::borrow::Cow;
use tree_sitter::{Language, Query};

const DEPTH: usize = 5;
const MARKER: &str = "; Ferron JUnit queries";

pub(super) fn extend(name: &str, grammar: &Language, runnables: &mut Option<Cow<'static, str>>) {
    let Some(source) = runnables.as_deref() else {
        return;
    };
    let Some(combined) = augmented(name, source) else {
        return;
    };
    // A changed extension grammar must not prevent the original language from loading.
    match Query::new(grammar, &combined) {
        Ok(_) => {
            *runnables = Some(Cow::Owned(combined));
            log::debug!("Ferron JUnit queries enabled for {name}");
        }
        Err(error) => {
            log::warn!("Using original {name} runnables after JUnit query error: {error}")
        }
    }
}

fn augmented(name: &str, source: &str) -> Option<String> {
    let (language, method_tag) = match name {
        "Java" => ("java", "java-test-method-nested"),
        "Kotlin" => ("kotlin", "kotlin-test-nested"),
        _ => return None,
    };
    if source.contains(MARKER) || source.contains(&format!("@{language}_parent_1_name")) {
        return None;
    }
    if !source.contains(method_tag)
        || !source.contains(&format!("{language}-test-class-nested"))
        || !source.contains(&format!("@{language}_outer_class_name"))
    {
        log::warn!("Using original {name} runnables: unrecognized nested JUnit rules");
        return None;
    }

    let mut combined = format!("{source}\n{MARKER}\n");
    for depth in 0..DEPTH {
        combined.push_str(&pattern(language, depth, Target::Container));
    }
    for depth in 2..=DEPTH {
        combined.push_str(&pattern(language, depth, Target::Method));
        combined.push_str(&pattern(language, depth, Target::Class));
    }
    Some(combined)
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Container,
    Method,
    Class,
}

fn pattern(language: &str, depth: usize, target: Target) -> String {
    let java = language == "java";
    let nested = |level| {
        let capture = format!("@_nested_{level}");
        let annotation = if java {
            format!("(marker_annotation name: (identifier) {capture})")
        } else {
            format!("(annotation (user_type (type_identifier) {capture}))")
        };
        format!(r#"(modifiers {annotation} (#eq? {capture} "Nested"))"#)
    };

    let method = target == Target::Method;
    let run = if method {
        format!("@run @{language}_method_name")
    } else {
        String::new()
    };
    let mut body = if target == Target::Container {
        format!("(class_declaration {})", nested(depth + 1))
    } else if java {
        format!(
            r#"(method_declaration
            (modifiers [(marker_annotation name: (identifier) @_test)
                        (annotation name: (identifier) @_test)])
            name: (identifier) {run}
            (#match? @_test "Test$"))"#
        )
    } else {
        format!(
            r#"(function_declaration
            (modifiers (annotation [(user_type (type_identifier) @_test)
                        (constructor_invocation (user_type (type_identifier) @_test))]))
            (simple_identifier) {run}
            (#match? @_test "^(Test|ParameterizedTest|RepeatedTest)$"))"#
        )
    };
    let identifier = if java {
        "name: (identifier)"
    } else {
        "(type_identifier)"
    };
    for level in (0..=depth).rev() {
        let capture = if level == depth {
            let run = if method { "" } else { " @run" };
            format!("@{language}_class_name{run}")
        } else if level == 0 {
            format!("@{language}_outer_class_name")
        } else {
            format!("@{language}_parent_{level}_name")
        };
        let annotation = if level == 0 {
            String::new()
        } else {
            nested(level)
        };
        body = format!(
            "(class_declaration {annotation}
          {identifier} {capture}
          (class_body {body}))"
        );
    }

    let prefix = if java {
        "program (package_declaration [(identifier) (scoped_identifier)] @java_package_name)?"
    } else {
        "(package_header (identifier) @kotlin_package_name)"
    };
    let tag = match (java, method) {
        (true, true) => "java-test-method",
        (false, true) => "kotlin-test",
        (true, false) => "java-test-class",
        (false, false) => "kotlin-test-class",
    };
    let suffix = if depth == 0 { "" } else { "-nested" };
    format!("({prefix}\n  {body} @_\n  (#set! tag {tag}{suffix}))\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const JAVA: &str = "((string) @run @java_outer_class_name (#set! tag java-test-method-nested))
        ((string) @run (#set! tag java-test-class-nested))";
    const KOTLIN: &str = "((string) @run @kotlin_outer_class_name (#set! tag kotlin-test-nested))
        ((string) @run (#set! tag kotlin-test-class-nested))";

    #[test]
    fn fresh_queries_preserve_each_release_and_do_not_accumulate() -> anyhow::Result<()> {
        for (name, source, prefix) in [("Java", JAVA, "java"), ("Kotlin", KOTLIN, "kotlin")] {
            for release in ["old", "new"] {
                let original = format!("{source}\n; {release}");
                let result = augmented(name, &original)
                    .ok_or_else(|| anyhow::anyhow!("missing rules for {name}"))?;
                assert!(result.starts_with(&original));
                assert_eq!(result.matches(MARKER).count(), 1);
                assert!(result.contains(&format!("@{prefix}_parent_4_name")));
                assert!(result.contains(&format!("@{prefix}_method_name")));
                assert!(augmented(name, &result).is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn unrelated_or_already_extended_queries_are_untouched() {
        assert!(augmented("Other", JAVA).is_none());
        assert!(augmented("Java", KOTLIN).is_none());
        assert!(augmented("Kotlin", "").is_none());
        assert!(augmented("Java", &format!("{JAVA}\n{MARKER}")).is_none());
        assert!(augmented("Kotlin", &format!("{KOTLIN} @kotlin_parent_1_name")).is_none());
    }

    #[test]
    fn incompatible_grammar_keeps_the_original_query() -> anyhow::Result<()> {
        let grammar = tree_sitter_json::LANGUAGE.into();
        Query::new(&grammar, JAVA)?;
        let mut runnables = Some(Cow::Borrowed(JAVA));
        extend("Java", &grammar, &mut runnables);
        assert!(matches!(runnables, Some(Cow::Borrowed(JAVA))));
        Ok(())
    }
}
