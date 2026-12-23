use super::{Command, HashMap, SharedString, StringMatch, StringMatchCandidate};
use gpui::{Action, OwnedMenu, OwnedMenuItem};
use settings::UiLanguage;
use std::collections::HashSet;

#[derive(Clone)]
pub(super) struct Labels {
    display: SharedString,
    alternate: SharedString,
}

pub(super) struct MenuIndex {
    language: UiLanguage,
    entries: HashMap<&'static str, Vec<(Box<dyn Action>, Labels)>>,
}

impl MenuIndex {
    pub(super) fn new(mut menus: Vec<OwnedMenu>, language: UiLanguage) -> Self {
        let mut index = Self {
            language,
            entries: HashMap::default(),
        };
        while let Some(menu) = menus.pop() {
            for item in menu.items {
                match item {
                    OwnedMenuItem::Submenu(submenu) => menus.push(submenu),
                    OwnedMenuItem::Action { name, action, .. } => {
                        let english = UiLanguage::English.menu_label(&name);
                        let russian = UiLanguage::Russian.menu_label(&name);
                        if english == russian {
                            continue;
                        }
                        let (display, alternate) = match language {
                            UiLanguage::English => (english, russian),
                            UiLanguage::Russian => (russian, english),
                        };
                        let labels = Labels {
                            display: display.to_owned().into(),
                            alternate: alternate.to_owned().into(),
                        };
                        index
                            .entries
                            .entry(action.name())
                            .or_default()
                            .push((action, labels));
                    }
                    _ => {}
                }
            }
        }
        index
    }

    pub(super) fn labels(&self, action: &dyn Action) -> Option<Labels> {
        let original =
            match action.name() {
                "agent_hub::ConnectProject" => "Agent Hub: Connect Project",
                "agent_hub::FindErrorsInSelection" => "Agent Hub: Find Errors",
                "agent_hub::RefactorSelection" => "Agent Hub: Refactoring",
                "agent_hub::TestSelection" => "Agent Hub: Tests",
                "agent_hub::DocumentSelection" => "Agent Hub: Documentation",
                "agent_hub::ReviewSelection" => "Agent Hub: Review",
                "agent_hub::ExplainCurrentLine" => "Agent Hub: Explain Current Line",
                "agent_hub::ExplainCurrentSymbol" => "Agent Hub: Explain Current Symbol",
                "agent_hub::ExplainSelection" => "Agent Hub: Explain Selection",
                "agent_hub::AddSelectionToTask" => "Agent Hub: Add Selection to Selected Task",
                "agent_hub::TogglePanel" => "Agent Hub: Toggle Panel",
                "agent_hub::OpenMemory" => "Agent Hub: Open Memory",
                "ferron::ToggleRun" => "Run",
                "ferron::ToggleProblems" => "Problems",
                "ferron::SearchEverywhere" => workspace::ferron::SEARCH_EVERYWHERE,
                "editor::Rename" => "Rename",
                "task::Rerun" => "Rerun task",
                "debugger::Stop" => "Stop debugging",
                _ => {
                    return self.entries.get(action.name())?.iter().find_map(
                        |(candidate, labels)| candidate.partial_eq(action).then(|| labels.clone()),
                    );
                }
            };
        let russian = UiLanguage::Russian.translate(original);
        let (display, alternate) = match self.language {
            UiLanguage::English => (original, russian),
            UiLanguage::Russian => (russian, original),
        };
        Some(Labels {
            display: display.into(),
            alternate: alternate.into(),
        })
    }
}

pub fn command_labels(cx: &gpui::App) -> impl Fn(&dyn Action) -> (String, String) + use<> {
    let index = MenuIndex::new(cx.get_menus().unwrap_or_default(), UiLanguage::current(cx));
    move |action| {
        let name = crate::humanize_action_name(action.name());
        if let Some(labels) = index.labels(action) {
            (
                labels.display.to_string(),
                format!("{} {} {name}", labels.display, labels.alternate).to_lowercase(),
            )
        } else {
            (name.to_string(), name.to_lowercase())
        }
    }
}

pub(super) fn candidates(commands: &[Command], searching: bool) -> Vec<StringMatchCandidate> {
    let mut candidates = Vec::with_capacity(commands.len());
    for (index, command) in commands.iter().enumerate() {
        let mut add = |name: &SharedString| candidates.push(StringMatchCandidate::new(index, name));
        if let Some(labels) = &command.labels {
            add(&labels.display);
            if searching {
                add(&labels.alternate);
                add(&command.name);
            }
        } else {
            add(&command.name);
        }
    }
    candidates
}

pub(super) fn localize_matches(commands: &[Command], matches: &mut Vec<StringMatch>) {
    let mut seen = HashSet::new();
    matches.retain_mut(|result| {
        let Some(command) = commands.get(result.candidate_id) else {
            return false;
        };
        if let Some(labels) = &command.labels {
            if !seen.insert(result.candidate_id) {
                return false;
            }
            if result.string != labels.display {
                // Byte offsets in an alias cannot highlight the translated label.
                result.positions.clear();
                result.string = labels.display.clone();
            }
        }
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Menu, MenuItem};
    use zed_actions::IncreaseBufferFontSize;

    #[test]
    fn bilingual_search_matches_studio_navigation_labels() {
        use workspace::ferron;
        for language in [UiLanguage::English, UiLanguage::Russian] {
            let menu = Menu::new("Go").items([
                MenuItem::action(ferron::SEARCH_EVERYWHERE, ferron::SearchEverywhere),
                MenuItem::action(ferron::GO_TO_FILE, workspace::ToggleFileFinder::default()),
                MenuItem::action(ferron::GO_TO_SYMBOL, workspace::ToggleProjectSymbols),
            ]);
            let index = MenuIndex::new(vec![menu.owned()], language);
            for (name, action) in [
                (
                    ferron::SEARCH_EVERYWHERE,
                    ferron::SearchEverywhere.boxed_clone(),
                ),
                (
                    ferron::GO_TO_FILE,
                    workspace::ToggleFileFinder::default().boxed_clone(),
                ),
                (
                    ferron::GO_TO_SYMBOL,
                    workspace::ToggleProjectSymbols.boxed_clone(),
                ),
            ] {
                let labels = index.labels(action.as_ref()).expect("navigation command");
                assert_eq!(labels.display.as_ref(), language.menu_label(name));
                assert_eq!(labels.display.as_ref(), language.translate(name));
                assert_ne!(labels.display, labels.alternate);
            }
        }
    }

    #[test]
    fn selection_actions_have_one_bilingual_result_each() {
        for (action, english, russian) in [
            (
                editor::RefactorSelection.boxed_clone(),
                "Agent Hub: Refactoring",
                "Agent Hub: Рефакторинг",
            ),
            (
                editor::TestSelection.boxed_clone(),
                "Agent Hub: Tests",
                "Agent Hub: Тесты",
            ),
            (
                editor::DocumentSelection.boxed_clone(),
                "Agent Hub: Documentation",
                "Agent Hub: Документация",
            ),
            (
                editor::ReviewSelection.boxed_clone(),
                "Agent Hub: Review",
                "Agent Hub: Ревью",
            ),
            (
                editor::ExplainSelection.boxed_clone(),
                "Agent Hub: Explain Selection",
                "Agent Hub: объяснить выделение",
            ),
            (
                editor::FindErrorsInSelection.boxed_clone(),
                "Agent Hub: Find Errors",
                "Agent Hub: найти ошибки",
            ),
        ] {
            for (language, display) in [
                (UiLanguage::Russian, russian),
                (UiLanguage::English, english),
            ] {
                let commands = [Command {
                    name: crate::humanize_action_name(action.name()).into(),
                    labels: MenuIndex::new(Vec::new(), language).labels(action.as_ref()),
                    action: action.boxed_clone(),
                    usage: None,
                }];
                for query in [
                    "agent hub".to_string(),
                    russian.to_lowercase(),
                    english.to_lowercase(),
                ] {
                    let mut matches = fuzzy_nucleo::match_strings(
                        &candidates(&commands, true),
                        &query,
                        Default::default(),
                    );
                    localize_matches(&commands, &mut matches);
                    assert_eq!(matches.len(), 1, "{query}");
                    assert_eq!(
                        matches.first().map(|item| item.string.as_ref()),
                        Some(display)
                    );
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn hub_panel_has_one_bilingual_result() {
        let action = agent_hub_ui::TogglePanel;
        for (language, display) in [
            (UiLanguage::Russian, "Agent Hub: переключить панель"),
            (UiLanguage::English, "Agent Hub: Toggle Panel"),
        ] {
            let commands = [Command {
                name: crate::humanize_action_name(action.name()).into(),
                labels: MenuIndex::new(Vec::new(), language).labels(&action),
                action: action.boxed_clone(),
                usage: None,
            }];
            for query in ["agent hub", "переключить панель", "agent hub toggle panel"]
            {
                let mut matches = fuzzy_nucleo::match_strings(
                    &candidates(&commands, true),
                    query,
                    Default::default(),
                );
                localize_matches(&commands, &mut matches);
                assert_eq!(matches.len(), 1, "{query}");
                assert_eq!(
                    matches.first().map(|item| item.string.as_ref()),
                    Some(display)
                );
            }
        }
    }

    #[test]
    fn bilingual_search_preserves_action_and_history_name() {
        for (language, display) in [
            (UiLanguage::Russian, "Увеличить шрифт"),
            (UiLanguage::English, "Zoom In"),
        ] {
            let action = IncreaseBufferFontSize::default();
            let menu = Menu::new("View").items([MenuItem::action("Zoom In", action.clone())]);
            let index = MenuIndex::new(vec![menu.owned()], language);
            assert!(
                index
                    .labels(&IncreaseBufferFontSize { persist: true })
                    .is_none()
            );
            let commands = [Command {
                name: crate::humanize_action_name(action.name()).into(),
                labels: index.labels(&action),
                action: action.boxed_clone(),
                usage: None,
            }];
            for query in [
                "",
                "увеличить",
                "zoom in",
                "zed: increase buffer font size",
                "i",
            ] {
                let mut matches = fuzzy_nucleo::match_strings(
                    &candidates(&commands, !query.is_empty()),
                    query,
                    Default::default(),
                );
                localize_matches(&commands, &mut matches);
                assert_eq!(matches.len(), 1, "{query}");
                let result = matches.first().expect("one match");
                assert_eq!(result.string.as_ref(), display);
                assert!(
                    result
                        .positions
                        .iter()
                        .all(|position| display.is_char_boundary(*position))
                );
                let command = commands.get(result.candidate_id).expect("existing command");
                assert!(command.action.partial_eq(&action));
                assert_eq!(command.name, "zed: increase buffer font size");
            }
        }
    }
}
