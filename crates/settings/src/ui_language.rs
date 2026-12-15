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

impl UiLanguage {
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
