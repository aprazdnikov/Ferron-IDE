use super::*;
use anyhow::{Context as _, Result, ensure};
use settings::{SettingsContent, UiLanguage};

pub(super) async fn run(
    language: UiLanguage,
    fs: Arc<dyn Fs>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let path = if cfg!(target_os = "windows") {
        dirs::config_dir().map(|directory| directory.join("Zed"))
    } else if cfg!(target_os = "macos") {
        dirs::home_dir().map(|directory| directory.join(".config/zed"))
    } else {
        std::env::var_os("FLATPAK_XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(dirs::config_dir)
            .map(|directory| directory.join("zed"))
    }
    .context("Zed")?
    .join("settings.json");
    let details = match language {
        UiLanguage::Russian => {
            "Перенести шрифт редактора, отступы, перенос строк, отображение пробелов, раскладку клавиш и режим Vim? Совпадающие настройки Ferron будут заменены."
        }
        UiLanguage::English => {
            "Import editor font, indentation, wrapping, whitespace display, base keymap and Vim mode? Matching Ferron preferences will be replaced."
        }
    };
    if !matches!(
        cx.prompt(
            gpui::PromptLevel::Warning,
            language.translate("Import Settings"),
            Some(&format!("{details}\n{}", path.display())),
            &[language.translate("Import"), language.translate("Cancel")],
        )
        .await,
        Ok(0)
    ) {
        return Ok(());
    }
    let text = fs.load(&path).await?;
    let (source, status) = settings::fallible_options::parse_json::<SettingsContent>(&text);
    if let settings::ParseStatus::Failed { error } = status {
        anyhow::bail!(error)
    }
    let source = source.context("settings.json")?;
    let defaults = source.project.all_languages.defaults;
    let font = source.theme;
    ensure!(
        font.buffer_font_family.is_some()
            || font.buffer_font_size.is_some()
            || defaults.tab_size.is_some()
            || defaults.hard_tabs.is_some()
            || defaults.soft_wrap.is_some()
            || defaults.preferred_line_length.is_some()
            || defaults.show_whitespaces.is_some()
            || source.base_keymap.is_some()
            || source.vim_mode.is_some(),
        match language {
            UiLanguage::Russian => "В файле нет поддерживаемых настроек редактора.",
            UiLanguage::English => "No supported editor preferences in this file.",
        }
    );
    let updated = cx.update(|_, cx| {
        settings::update_settings_file_with_completion(fs, cx, move |settings, _| {
            if let Some(value) = font.buffer_font_family {
                settings.theme.buffer_font_family = Some(value);
            }
            if let Some(value) = font.buffer_font_size {
                settings.theme.buffer_font_size = Some(value);
            }
            if let Some(value) = source.base_keymap {
                settings.base_keymap = Some(value);
            }
            if let Some(value) = source.vim_mode {
                settings.vim_mode = Some(value);
            }
            let target = &mut settings.project.all_languages.defaults;
            if let Some(value) = defaults.tab_size {
                target.tab_size = Some(value);
            }
            if let Some(value) = defaults.hard_tabs {
                target.hard_tabs = Some(value);
            }
            if let Some(value) = defaults.soft_wrap {
                target.soft_wrap = Some(value);
            }
            if let Some(value) = defaults.preferred_line_length {
                target.preferred_line_length = Some(value);
            }
            if let Some(value) = defaults.show_whitespaces {
                target.show_whitespaces = Some(value);
            }
        })
    })?;
    updated.await??;
    cx.update(|window, cx| {
        SettingsImportState::update(cx, |state, _| state.zed = true);
        window.refresh();
    })?;
    Ok(())
}
