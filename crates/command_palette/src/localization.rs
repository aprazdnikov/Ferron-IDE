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
                "ferron::ToggleRun" => "Run",
                "ferron::ToggleProblems" => "Problems",
                "ferron::SearchEverywhere" => "Search Everywhere",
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
