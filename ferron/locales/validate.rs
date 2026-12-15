use std::{collections::BTreeMap, error::Error};

fn parameters(text: &str) -> Vec<&str> {
    let mut names = text
        .split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
}

fn main() -> Result<(), Box<dyn Error>> {
    for locale in ["en-US", "ru-RU"] {
        println!("cargo:rerun-if-changed=../../ferron/locales/{locale}/ui.json");
    }
    let english: BTreeMap<String, String> = serde_json::from_str(include_str!("en-US/ui.json"))?;
    let russian: BTreeMap<String, String> = serde_json::from_str(include_str!("ru-RU/ui.json"))?;
    for (key, source) in &english {
        let translation = russian
            .get(key)
            .ok_or_else(|| format!("Missing Russian translation for {key}"))?;
        if source.trim().is_empty()
            || translation.trim().is_empty()
            || parameters(source) != parameters(translation)
        {
            return Err(format!("Empty text or inconsistent placeholders for {key}").into());
        }
    }
    if let Some(key) = russian.keys().find(|key| !english.contains_key(*key)) {
        return Err(format!("Missing English translation for {key}").into());
    }
    Ok(())
}
