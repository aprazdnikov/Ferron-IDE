"""Build copies of the Java and Kotlin language extensions with deeper JUnit runnables."""

import argparse
import shutil
from pathlib import Path


def query(language, depth, kind):
    java = language == "java"
    tag = "java-test-method" if java else "kotlin-test"
    if kind != "method":
        tag = f"{language}-test-class"
    if depth:
        tag += "-nested"

    def nested(level):
        name = f"@_nested_{level}"
        annotation = (f"(marker_annotation name: (identifier) {name})" if java else
                      f"(annotation (user_type (type_identifier) {name}))")
        return f'(modifiers {annotation} (#eq? {name} "Nested"))'

    if kind == "container":
        body = f"(class_declaration {nested(depth + 1)})"
    else:
        run = f"@run @{language}_method_name" if kind == "method" else ""
        if java:
            body = f"""(method_declaration
            (modifiers [(marker_annotation name: (identifier) @_test)
                        (annotation name: (identifier) @_test)])
            name: (identifier) {run}
            (#match? @_test "Test$"))"""
        else:
            body = f"""(function_declaration
            (modifiers (annotation [(user_type (type_identifier) @_test)
                        (constructor_invocation (user_type (type_identifier) @_test))]))
            (simple_identifier) {run}
            (#match? @_test "^(Test|ParameterizedTest|RepeatedTest)$"))"""

    identifier = "name: (identifier)" if java else "(type_identifier)"
    for level in reversed(range(depth + 1)):
        if level == depth:
            capture = f"@{language}_class_name"
            if kind != "method":
                capture += " @run"
        elif level == 0:
            capture = f"@{language}_outer_class_name"
        else:
            capture = f"@{language}_parent_{level}_name"
        body = f"""(class_declaration {nested(level) if level else ""}
          {identifier} {capture}
          (class_body {body}))"""

    prefix = ("program (package_declaration [(identifier) (scoped_identifier)] @java_package_name)?"
              if java else "(package_header (identifier) @kotlin_package_name)")
    return f'({prefix}\n  {body} @_\n  (#set! tag {tag}))\n'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("installed", type=Path, help="directory containing java/ and kotlin/")
    parser.add_argument("output", type=Path, help="new directory for the two extension copies")
    parser.add_argument("--depth", type=int, default=5, choices=range(2, 11))
    args = parser.parse_args()
    if args.output.exists() or args.output.resolve().is_relative_to(args.installed.resolve()):
        parser.error("Choose a new output directory outside the installed extensions")
    marker = "; Ferron JUnit queries"
    additions = {}
    for language in ("java", "kotlin"):
        relative = Path(language, "languages", language, "runnables.scm")
        original = (args.installed / relative).read_text()
        if marker in original or f"{language}-test-class-nested" not in original:
            parser.error(f"Expected an original extension with nested test tags in {relative}")
        patterns = [query(language, level, "container") for level in range(args.depth)]
        for level in range(2, args.depth + 1):
            patterns.extend(query(language, level, kind) for kind in ("method", "class"))
        additions[relative] = original + "\n" + marker + "\n" + "\n".join(patterns)
    for relative, content in additions.items():
        language = relative.parts[0]
        shutil.copytree(args.installed / language, args.output / language)
        (args.output / relative).write_text(content)


if __name__ == "__main__":
    main()
