use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    language: String,
    source: String,
    code: String,
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    version: u32,
    rules: Vec<Rule>,
}

pub(super) fn merge(existing: &[Rule], json: &str) -> Result<Vec<Rule>, &'static str> {
    let invalid = "Invalid rule catalog";
    if json.len() > 512 * 1024 {
        return Err(invalid);
    }
    let file: RuleFile = serde_json::from_str(json).map_err(|_| invalid)?;
    if file.version != 1 || file.rules.is_empty() {
        return Err(invalid);
    }
    let mut entries = BTreeMap::new();
    for rule in existing.iter().chain(&file.rules) {
        for (value, limit) in [
            (&rule.language, 64),
            (&rule.source, 96),
            (&rule.code, 128),
            (&rule.description, 300),
        ] {
            if value.trim() != value
                || value.is_empty()
                || value.chars().count() > limit
                || value.chars().any(char::is_control)
            {
                return Err(invalid);
            }
        }
        entries.insert((&rule.language, &rule.source, &rule.code), rule);
        if entries.len() > 500 {
            return Err(invalid);
        }
    }
    Ok(entries.into_values().cloned().collect())
}

pub(super) fn populate(report: &mut Report, custom: &[Rule], locale: UiLanguage) {
    let mut add = |language: &str, source: &str, code: &str, description: &str| {
        let summary = report
            .languages
            .entry(language.to_owned())
            .or_default()
            .entry((source.to_owned(), code.to_owned()))
            .or_default();
        summary.description = description.to_owned();
    };
    for &(languages, source, entries) in BUILTINS {
        for language in languages {
            for &(code, english, russian) in entries {
                add(
                    language,
                    source,
                    code,
                    match locale {
                        UiLanguage::Russian => russian,
                        UiLanguage::English => english,
                    },
                );
            }
        }
    }
    for rule in custom {
        add(&rule.language, &rule.source, &rule.code, &rule.description);
    }
    for (language, rules) in &mut report.languages {
        for ((source, code), summary) in rules {
            if summary.description.is_empty()
                && let Some((provider, id)) = alias(source, code)
                && let Some((_, english, russian)) = BUILTINS
                    .iter()
                    .filter(|(languages, name, _)| {
                        languages.contains(&language.as_str()) && *name == provider
                    })
                    .flat_map(|(_, _, entries)| entries.iter())
                    .find(|(key, _, _)| *key == id)
            {
                summary.description = match locale {
                    UiLanguage::Russian => *russian,
                    UiLanguage::English => *english,
                }
                .into();
            }
        }
    }
}

pub(super) fn alias<'a>(source: &str, code: &'a str) -> Option<(&'static str, &'a str)> {
    match source {
        "typescript" => Some(("ts", code)),
        "Kotlin" => Some(("kotlin", code)),
        "clippy" if !code.starts_with("clippy::") => BUILTINS
            .iter()
            .find(|(_, provider, _)| *provider == "clippy")?
            .2
            .iter()
            .find(|(key, _, _)| key.strip_prefix("clippy::") == Some(code))
            .map(|(key, _, _)| ("clippy", *key)),
        _ => None,
    }
}

type Group = (
    &'static [&'static str],
    &'static str,
    &'static [(&'static str, &'static str, &'static str)],
);
const BUILTINS: &[Group] = &[
    (
        &["Rust"],
        "rustc",
        &[
            ("unused_imports", "Unused import", "Неиспользуемый импорт"),
            (
                "unused_variables",
                "Unused variable",
                "Неиспользуемая переменная",
            ),
            ("unused_mut", "Unnecessary mutability", "Лишний mut"),
            (
                "dead_code",
                "Unreachable or unused item",
                "Неиспользуемый элемент",
            ),
            ("unreachable_code", "Unreachable code", "Недостижимый код"),
            (
                "unused_must_use",
                "Ignored return value",
                "Результат вызова проигнорирован",
            ),
            (
                "non_snake_case",
                "Expected snake_case",
                "Ожидается snake_case",
            ),
            ("E0308", "Mismatched types", "Несовместимые типы"),
            ("E0382", "Use after move", "Использование после перемещения"),
            ("E0425", "Unknown value", "Значение не найдено"),
            ("E0502", "Conflicting borrows", "Конфликт заимствований"),
        ],
    ),
    (
        &["Rust"],
        "clippy",
        &[
            ("clippy::unwrap_used", "Call to unwrap", "Вызов unwrap"),
            (
                "clippy::needless_return",
                "Unnecessary return",
                "Лишний return",
            ),
            (
                "clippy::redundant_clone",
                "Redundant clone",
                "Лишнее клонирование",
            ),
        ],
    ),
    (
        &["Python"],
        "Ruff",
        &[
            ("F401", "Unused import", "Неиспользуемый импорт"),
            ("F811", "Redefined name", "Повторное определение имени"),
            ("F821", "Undefined name", "Неопределённое имя"),
            (
                "F841",
                "Unused local variable",
                "Неиспользуемая локальная переменная",
            ),
            ("E501", "Line too long", "Слишком длинная строка"),
            ("E722", "Bare except", "Не указан тип исключения"),
            ("I001", "Unsorted imports", "Нарушен порядок импортов"),
            (
                "B006",
                "Mutable default argument",
                "Изменяемый аргумент по умолчанию",
            ),
        ],
    ),
    (
        &["Python"],
        "Pyright",
        &[
            (
                "reportMissingImports",
                "Unresolved import",
                "Импорт не найден",
            ),
            (
                "reportUndefinedVariable",
                "Undefined variable",
                "Неопределённая переменная",
            ),
            (
                "reportArgumentType",
                "Incorrect argument type",
                "Неверный тип аргумента",
            ),
            (
                "reportReturnType",
                "Incorrect return type",
                "Неверный тип результата",
            ),
        ],
    ),
    (
        &["JavaScript", "TypeScript", "TSX"],
        "eslint",
        &[
            (
                "no-unused-vars",
                "Unused variable",
                "Неиспользуемая переменная",
            ),
            ("no-undef", "Undefined name", "Неопределённое имя"),
            ("no-console", "Console call", "Вызов console"),
            ("no-debugger", "Debugger statement", "Инструкция debugger"),
            (
                "eqeqeq",
                "Use strict equality",
                "Требуется строгое сравнение",
            ),
            ("prefer-const", "Prefer const", "Можно использовать const"),
            ("no-unreachable", "Unreachable code", "Недостижимый код"),
        ],
    ),
    (
        &["TypeScript", "TSX"],
        "ts",
        &[
            ("2304", "Unknown name", "Имя не найдено"),
            ("2307", "Module not found", "Модуль не найден"),
            (
                "2322",
                "Incompatible assignment",
                "Несовместимые типы при присваивании",
            ),
            ("2339", "Unknown property", "Свойство не найдено"),
            ("2345", "Incompatible argument", "Несовместимый аргумент"),
            ("6133", "Unused declaration", "Неиспользуемое объявление"),
        ],
    ),
    (
        &["Go"],
        "compiler",
        &[
            ("UnusedImport", "Unused import", "Неиспользуемый импорт"),
            ("UnusedVar", "Unused variable", "Неиспользуемая переменная"),
            ("UndeclaredName", "Undeclared name", "Необъявленное имя"),
            (
                "IncompatibleAssign",
                "Incompatible assignment",
                "Несовместимые типы при присваивании",
            ),
        ],
    ),
    (
        &["Java"],
        "Java",
        &[
            ("268435844", "Unused import", "Неиспользуемый импорт"),
            ("16777218", "Unresolved type", "Тип не найден"),
            (
                "536870973",
                "Unused local variable",
                "Неиспользуемая локальная переменная",
            ),
        ],
    ),
    (
        &["Kotlin"],
        "kotlin",
        &[
            ("UNUSED_IMPORT", "Unused import", "Неиспользуемый импорт"),
            (
                "UNUSED_VARIABLE",
                "Unused variable",
                "Неиспользуемая переменная",
            ),
            (
                "UNRESOLVED_REFERENCE",
                "Unresolved reference",
                "Неразрешённая ссылка",
            ),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    const CUSTOM: &str = r#"{"version":1,"rules":[{"language":"Rust","source":"rustc","code":"unused_variables","description":"Custom"}]}"#;

    #[test]
    fn every_builtin_has_a_matching_example() {
        for &(languages, source, rules) in BUILTINS {
            for language in languages {
                for (code, _, _) in rules {
                    assert!(
                        example(language, source, code)
                            .is_some_and(|(before, after)| before != after),
                        "{source} {code}"
                    );
                }
            }
        }
        assert!(example("Rust", "other", "unused_variables").is_none());
    }
    #[test]
    fn catalog_is_unique_and_preserves_live_messages() -> anyhow::Result<()> {
        let mut report = Report::default();
        populate(&mut report, &[], UiLanguage::Russian);
        let expected: usize = BUILTINS
            .iter()
            .map(|(languages, _, rules)| languages.len() * rules.len())
            .sum();
        assert_eq!(
            report.languages.values().map(BTreeMap::len).sum::<usize>(),
            expected
        );
        let key = ("rustc".to_owned(), "unused_variables".to_owned());
        let summary = report
            .languages
            .get_mut("Rust")
            .and_then(|rules| rules.get_mut(&key))
            .ok_or_else(|| anyhow::anyhow!("missing Rust rule"))?;
        assert_eq!(summary.count, 0);
        assert_eq!(summary.description, "Неиспользуемая переменная");
        summary.count = 2;
        summary.message = "Live".into();
        summary.level = Some(Level::Warning);
        let custom = merge(&[], CUSTOM).map_err(anyhow::Error::msg)?;
        populate(&mut report, &custom, UiLanguage::English);
        let summary = report
            .languages
            .get("Rust")
            .and_then(|rules| rules.get(&key))
            .ok_or_else(|| anyhow::anyhow!("missing merged rule"))?;
        assert_eq!(summary.count, 2);
        assert_eq!(summary.message, "Live");
        assert_eq!(summary.level, Some(Level::Warning));
        assert_eq!(summary.description, "Custom");
        Ok(())
    }

    #[test]
    fn imports_update_by_identity_and_validate_before_saving() -> anyhow::Result<()> {
        let custom = merge(&[], CUSTOM).map_err(anyhow::Error::msg)?;
        let updated =
            merge(&custom, &CUSTOM.replace("Custom", "Updated")).map_err(anyhow::Error::msg)?;
        assert_eq!(updated.len(), 1);
        assert_eq!(
            updated.first().map(|rule| rule.description.as_str()),
            Some("Updated")
        );
        for invalid in [
            CUSTOM.replace("1", "2"),
            CUSTOM.replace("Rust", " "),
            CUSTOM.replace("Custom", &"a".repeat(301)),
            CUSTOM.replace("rustc", "rustc\\n"),
            "{}".into(),
        ] {
            assert!(merge(&custom, &invalid).is_err());
        }
        Ok(())
    }
}

pub(super) fn example(
    language: &str,
    source: &str,
    code: &str,
) -> Option<(&'static str, &'static str)> {
    let (source, code) = alias(source, code).unwrap_or((source, code));
    if !BUILTINS
        .iter()
        .any(|(languages, provider, _)| languages.contains(&language) && *provider == source)
    {
        return None;
    }
    Some(match (source, code) {
        ("rustc", "unused_imports") => ("use std::io; fn main() {}", "fn main() {}"),
        ("rustc", "unused_variables") => ("let result = compute();", "let _result = compute();"),
        ("rustc", "unused_mut") => (
            "let mut x = 1; print!(\"{x}\");",
            "let x = 1; print!(\"{x}\");",
        ),
        ("rustc", "dead_code") => (
            "fn ping() {} fn main() {}",
            "fn ping() {} fn main() { ping(); }",
        ),
        ("rustc", "unreachable_code") => ("return; log();", "log(); return;"),
        ("rustc", "unused_must_use") => ("file.flush();", "file.flush()?;"),
        ("rustc", "non_snake_case") => ("fn loadFile() {}", "fn load_file() {}"),
        ("rustc", "E0308") => ("let n: u32 = \"5\";", "let n: u32 = 5;"),
        ("rustc", "E0382") => (
            "drop(name); print!(\"{name}\");",
            "print!(\"{name}\"); drop(name);",
        ),
        ("rustc", "E0425") => ("let n = 1; use_id(m);", "let n = 1; use_id(n);"),
        ("rustc", "E0502") => (
            "let r = &v; v.push(1); show(r);",
            "let r = &v; show(r); v.push(1);",
        ),
        ("clippy", "clippy::unwrap_used") => ("let file = open().unwrap();", "let file = open()?;"),
        ("clippy", "clippy::needless_return") => {
            ("fn one() -> i32 { return 1; }", "fn one() -> i32 { 1 }")
        }
        ("clippy", "clippy::redundant_clone") => (
            "fn take(s: String) { send(s.clone()); }",
            "fn take(s: String) { send(s); }",
        ),
        ("Ruff", "F401") => ("import os; print(1)", "print(1)"),
        ("Ruff", "F811") => (
            "from a import f; from b import f",
            "from a import f; from b import f as g",
        ),
        ("Ruff", "F821") | ("Pyright", "reportUndefinedVariable") => {
            ("count = 1; print(cout)", "count = 1; print(count)")
        }
        ("Ruff", "F841") => ("def run(): result = load()", "def run(): return load()"),
        ("Ruff", "E501") => (
            "send(first_argument, second_argument, third_argument)",
            "send(\n    first_argument, second_argument,\n    third_argument,\n)",
        ),
        ("Ruff", "E722") => ("except: pass", "except ValueError: pass"),
        ("Ruff", "I001") => ("import sys\nimport os", "import os\nimport sys"),
        ("Ruff", "B006") => (
            "def add(items=[]): ...",
            "def add(items=None):\n    if items is None: items = []",
        ),
        ("Pyright", "reportMissingImports") => ("import pathilb", "import pathlib"),
        ("Pyright", "reportArgumentType") => ("len(123)", "len(str(123))"),
        ("Pyright", "reportReturnType") => {
            ("def one() -> int: return '1'", "def one() -> int: return 1")
        }
        ("eslint", "no-unused-vars") => ("const value = load();", "consume(load());"),
        ("eslint", "no-undef") | ("ts", "2304") => {
            ("const id = 1; load(ID);", "const id = 1; load(id);")
        }
        ("eslint", "no-console") => ("console.log(id);", "logger.info(id);"),
        ("eslint", "no-debugger") => ("debugger; run();", "run();"),
        ("eslint", "eqeqeq") => ("id == 1", "id === 1"),
        ("eslint", "prefer-const") => ("let id = 1; load(id);", "const id = 1; load(id);"),
        ("eslint", "no-unreachable") => ("return; run();", "run(); return;"),
        ("ts", "2307") => ("import './utlis';", "import './utils';"),
        ("ts", "2322") => ("const n: number = '1';", "const n: number = 1;"),
        ("ts", "2339") => ("name.lenght", "name.length"),
        ("ts", "2345") => ("Math.floor('1')", "Math.floor(1)"),
        ("ts", "6133") => (
            "function f() { const n = 1; }",
            "function f() { return 1; }",
        ),
        ("compiler", "UnusedImport") => ("import \"fmt\"\nfunc main() {}", "func main() {}"),
        ("compiler", "UnusedVar") => ("func run() { n := 1 }", "func run() { n := 1; print(n) }"),
        ("compiler", "UndeclaredName") => ("id := 1; print(ID)", "id := 1; print(id)"),
        ("compiler", "IncompatibleAssign") => ("var n int = \"1\"", "var n int = 1"),
        ("Java", "268435844") => ("import java.util.List; class A {}", "class A {}"),
        ("Java", "16777218") => ("Strng name;", "String name;"),
        ("Java", "536870973") => ("int n = read();", "int n = read(); use(n);"),
        ("kotlin", "UNUSED_IMPORT") => ("import java.util.Date\nfun run() {}", "fun run() {}"),
        ("kotlin", "UNUSED_VARIABLE") => (
            "fun run() { val n = read() }",
            "fun run() { val n = read(); print(n) }",
        ),
        ("kotlin", "UNRESOLVED_REFERENCE") => ("val id = 1; print(ID)", "val id = 1; print(id)"),
        _ => return None,
    })
}

pub(super) fn installed(root: &str) -> std::io::Result<BTreeSet<(String, String, String)>> {
    let mut found = BTreeSet::default();
    let modules = std::path::Path::new(root).join("node_modules");
    for (directory, prefix) in [
        ("eslint/lib/rules", ""),
        (
            "@typescript-eslint/eslint-plugin/dist/rules",
            "@typescript-eslint/",
        ),
    ] {
        let entries = match std::fs::read_dir(modules.join(directory)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries.take(600) {
            let entry = entry?;
            let name = entry.file_name();
            let Some(code) = name.to_str().and_then(|name| name.strip_suffix(".js")) else {
                continue;
            };
            if code == "index"
                || code.is_empty()
                || !code
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            for language in ["TypeScript", "TSX", "JavaScript"] {
                if language == "JavaScript" && !prefix.is_empty() {
                    continue;
                }
                found.insert((
                    language.to_owned(),
                    "eslint".to_owned(),
                    format!("{prefix}{code}"),
                ));
            }
        }
    }
    Ok(found)
}
