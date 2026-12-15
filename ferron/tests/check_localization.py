"""Audit the settings inventory and explicit Ferron labels after updating Zed."""

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def unique_keys(items):
    catalog = {}
    for key, value in items:
        if key in catalog:
            raise ValueError(f"Duplicate localization key {key}")
        catalog[key] = value
    return catalog


def literals(prefix, source):
    return {
        json.loads(value)
        for value in re.findall(prefix + r'("(?:[^"\\]|\\.)*")', source)
    }


def audit():
    catalogs = []
    for locale in ("en-US", "ru-RU"):
        path = ROOT / "ferron/locales" / locale / "ui.json"
        catalogs.append(json.loads(path.read_text(), object_pairs_hook=unique_keys))
    english, russian = catalogs
    if english.keys() != russian.keys():
        raise ValueError(english.keys() ^ russian.keys())
    labels = set(english.values())
    settings = ROOT / "crates/settings_ui/src/page_data.rs"
    titles = set()
    descriptions = set()
    for page in [settings, *(settings.parent / "pages").rglob("*.rs")]:
        source = page.read_text()
        titles.update(literals(r"(?:title:\s*|SectionHeader\(\s*)", source))
        descriptions.update(literals(r"description:\s*(?:Some\(\s*)?", source))
    missing = (titles | descriptions) - labels
    for path in (ROOT / "crates").glob("*/src/**/*.rs"):
        source = path.read_text()
        if "UiLanguage::label" in source:
            references = literals(r"UiLanguage::label\(\s*_?cx,\s*", source)
            missing.update(set(references) - labels)
    if missing:
        raise ValueError(f"Missing labels: {sorted(missing)}")
    print(
        f"{len(english)} translation keys, {len(titles)} distinct settings titles, {len(descriptions)} descriptions"
    )


if __name__ == "__main__":
    audit()
