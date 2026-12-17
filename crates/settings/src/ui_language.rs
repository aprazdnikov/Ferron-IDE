use crate::{self as settings, RegisterSetting, Settings, SettingsContent, UiLanguageContent};
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub enum UiLanguage {
    English,
    Russian,
}

impl Settings for UiLanguage {
    fn from_settings(content: &SettingsContent) -> Self {
        match content.ui_language.unwrap_or_default() {
            UiLanguageContent::English => Self::English,
            UiLanguageContent::Russian => Self::Russian,
            UiLanguageContent::System => {
                Self::from_locale(&sys_locale::get_locale().unwrap_or_default())
            }
        }
    }
}

type Catalog = BTreeMap<String, String>;

fn load_catalog(source: &str) -> Catalog {
    serde_json::from_str(source).unwrap_or_else(|error| {
        log::error!("Invalid Ferron translation catalog: {error}");
        Catalog::new()
    })
}

static ENGLISH: LazyLock<Catalog> =
    LazyLock::new(|| load_catalog(include_str!("../../../ferron/locales/en-US/ui.json")));
static RUSSIAN: LazyLock<Catalog> =
    LazyLock::new(|| load_catalog(include_str!("../../../ferron/locales/ru-RU/ui.json")));

// Upstream uses the original menu names as identifiers for actions like F10.
static MENU_KEYS: LazyLock<BTreeMap<&str, &str>> = LazyLock::new(|| {
    ENGLISH
        .iter()
        .filter(|(key, _)| is_menu_key(key))
        .map(|(key, label)| (label.as_str(), key.as_str()))
        .collect()
});

fn is_menu_key(key: &str) -> bool {
    ["menu-", "view-", "project-", "editor-"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

static UI_KEYS: LazyLock<BTreeMap<&str, &str>> = LazyLock::new(|| {
    ENGLISH
        .iter()
        .filter(|(key, _)| key.starts_with("ui-"))
        .map(|(key, value)| (value.as_str(), key.as_str()))
        .collect()
});

impl UiLanguage {
    pub fn current(cx: &gpui::App) -> Self {
        Self::try_get(cx).copied().unwrap_or(Self::English)
    }

    pub fn label(cx: &gpui::App, original: &'static str) -> &'static str {
        Self::current(cx).translate(original)
    }

    pub fn translate<'a>(self, original: &'a str) -> &'a str {
        if self == Self::English {
            return original;
        }
        UI_KEYS
            .get(original)
            .and_then(|key| self.lookup(key))
            .unwrap_or_else(|| self.menu_label(original))
    }

    fn plural(
        self,
        count: usize,
        one: &str,
        few: &str,
        many: &str,
        fallback: &'static str,
    ) -> String {
        let key = match self {
            Self::Russian if (11..=14).contains(&(count % 100)) => many,
            Self::Russian if (2..=4).contains(&(count % 10)) => few,
            Self::Russian if count % 10 == 1 => one,
            _ if count == 1 => one,
            _ => many,
        };
        self.text(key, fallback)
            .replace("{count}", &count.to_string())
    }

    pub fn usage_count(self, count: usize) -> String {
        self.plural(
            count,
            "count-usages-one",
            "count-usages-few",
            "count-usages-many",
            "{count} usages",
        )
    }

    pub fn warning_count(self, count: usize) -> String {
        self.plural(
            count,
            "count-warnings-one",
            "count-warnings-few",
            "count-warnings-many",
            "Show {count} warnings",
        )
    }

    pub fn remaining_files(self, count: usize) -> String {
        self.plural(
            count,
            "count-files-one",
            "count-files-few",
            "count-files-many",
            ".. and {count} more",
        )
    }

    pub fn menu_label<'a>(self, original: &'a str) -> &'a str {
        if original == "Zed" {
            return "Ferron IDE";
        }
        MENU_KEYS
            .get(original)
            .and_then(|key| self.lookup(key))
            .unwrap_or(original)
    }

    fn from_locale(locale: &str) -> Self {
        match locale.split(['-', '_', '.', '@']).next() {
            Some(language) if language.eq_ignore_ascii_case("ru") => Self::Russian,
            _ => Self::English,
        }
    }

    pub fn text(self, key: &str, fallback: &'static str) -> &'static str {
        self.lookup(key).unwrap_or_else(|| {
            log::warn!("Missing Ferron translation key {key}");
            fallback
        })
    }

    fn lookup(self, key: &str) -> Option<&'static str> {
        let catalog = match self {
            Self::English => &ENGLISH,
            Self::Russian => &RUSSIAN,
        };
        Self::lookup_in(catalog, key)
    }

    fn lookup_in<'a>(catalog: &'a Catalog, key: &str) -> Option<&'a str> {
        catalog
            .get(key)
            .or_else(|| ENGLISH.get(key))
            .map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SettingsStore;

    #[test]
    fn resolves_system_locale() {
        for locale in ["ru", "RU", "ru_RU.UTF-8", "ru-KZ", "ru_RU@variant"] {
            assert_eq!(UiLanguage::from_locale(locale), UiLanguage::Russian);
        }
        for locale in ["C", "en-US", "", "unknown", "rust"] {
            assert_eq!(UiLanguage::from_locale(locale), UiLanguage::English);
        }
    }

    #[test]
    fn catalogs_match_and_preserve_untranslated_labels() {
        assert!(!ENGLISH.is_empty());
        assert!(ENGLISH.keys().eq(RUSSIAN.keys()));
        assert_eq!(
            MENU_KEYS.len(),
            ENGLISH.keys().filter(|key| is_menu_key(key)).count()
        );
        assert_eq!(
            UiLanguage::lookup_in(&Catalog::new(), "view-zoom-in"),
            Some("Zoom In")
        );
        assert!(
            ENGLISH
                .values()
                .chain(RUSSIAN.values())
                .all(|value| !value.trim().is_empty())
        );
        assert_eq!(UiLanguage::Russian.menu_label("Zoom In"), "Увеличить шрифт");
        assert_eq!(UiLanguage::English.menu_label("Zoom In"), "Zoom In");
        assert_eq!(
            UiLanguage::Russian.menu_label("New upstream item"),
            "New upstream item"
        );
        assert_eq!(
            UiLanguage::Russian.text("missing-key", "Original"),
            "Original"
        );
    }

    #[test]
    fn russian_file_forms() {
        for (number, ending) in [
            (0, "файлов"),
            (1, "файл"),
            (2, "файла"),
            (5, "файлов"),
            (11, "файлов"),
            (21, "файл"),
            (22, "файла"),
            (25, "файлов"),
            (114, "файлов"),
        ] {
            assert_eq!(
                UiLanguage::Russian.remaining_files(number),
                format!("… и ещё {number} {ending}")
            );
        }
    }

    #[test]
    fn usage_forms() {
        for (number, noun) in [
            (0, "использований"),
            (1, "использование"),
            (2, "использования"),
            (11, "использований"),
            (21, "использование"),
            (114, "использований"),
        ] {
            assert_eq!(
                UiLanguage::Russian.usage_count(number),
                format!("{number} {noun}")
            );
        }
        assert_eq!(UiLanguage::English.usage_count(1), "1 usage");
        assert_eq!(UiLanguage::English.usage_count(2), "2 usages");
    }

    #[test]
    fn russian_warning_forms() {
        for (number, ending) in [
            (0, "предупреждений"),
            (1, "предупреждение"),
            (2, "предупреждения"),
            (5, "предупреждений"),
            (11, "предупреждений"),
            (14, "предупреждений"),
            (21, "предупреждение"),
            (102, "предупреждения"),
            (111, "предупреждений"),
        ] {
            assert_eq!(
                UiLanguage::Russian.warning_count(number),
                format!("Показать {number} {ending}")
            );
        }
        assert_eq!(UiLanguage::English.warning_count(21), "Show 21 warnings");
        assert_eq!(UiLanguage::English.warning_count(1), "Show 1 warning");
    }

    #[test]
    fn labels_preserve_unknown_text_and_english() {
        assert_eq!(UiLanguage::Russian.translate("Problems"), "Проблемы");
        assert_eq!(UiLanguage::English.translate("Problems"), "Problems");
        assert_eq!(
            UiLanguage::Russian.translate("Run файл.txt"),
            "Run файл.txt"
        );
        assert_eq!(
            UI_KEYS.len(),
            ENGLISH.keys().filter(|key| key.starts_with("ui-")).count()
        );
    }

    #[gpui::test]
    fn language_changes_with_user_settings(cx: &mut gpui::App) {
        let mut store = SettingsStore::test(cx);
        for (locale, expected) in [
            ("ru-RU", UiLanguage::Russian),
            ("en-US", UiLanguage::English),
            ("ru", UiLanguage::Russian),
            ("unknown", UiLanguage::English),
        ] {
            store
                .set_user_settings(&format!(r#"{{"ui_language":"{locale}"}}"#), cx)
                .expect("valid user settings");
            assert_eq!(*store.get::<UiLanguage>(None), expected);
        }
    }
}
