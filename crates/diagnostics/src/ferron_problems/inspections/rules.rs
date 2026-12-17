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
