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
        catalogs.append(json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_keys))
    english, russian = catalogs
    if english.keys() != russian.keys():
        raise ValueError(english.keys() ^ russian.keys())
    labels = set(english.values())
    settings = ROOT / "crates/settings_ui/src/page_data.rs"
    titles = set()
    descriptions = set()
    for page in [settings, *(settings.parent / "pages").rglob("*.rs")]:
        source = page.read_text(encoding="utf-8")
        titles.update(literals(r"(?:title:\s*|SectionHeader\(\s*)", source))
        descriptions.update(literals(r"description:\s*(?:Some\(\s*)?", source))
    menu_labels = {
        label
        for key, label in english.items()
        if key.startswith(("menu-", "view-", "project-", "editor-"))
    }
    menu_source = (ROOT / "crates/zed/src/zed/app_menus.rs").read_text(encoding="utf-8")
    help_menu = menu_source.partition('name: "Help"')[2].partition("],")[0]
    if "zed_actions::OpenLicenses" not in help_menu:
        raise ValueError("Missing Ferron license action in Help")
    for stale in ("EmailZed", "OpenZedRepo", "zed.dev", "zeddotdev", "OpenTelemetryLog"):
        if stale in help_menu:
            raise ValueError(f"Unexpected upstream Help link: {stale}")
    menus = literals(
        r"(?:name:|MenuItem::(?:os_action|action|os_submenu)\(|Menu::new\()\s*",
        menu_source,
    )
    menus.update(
        literals(
            r"pub const [A-Z_]+: &str = ",
            (ROOT / "crates/workspace/src/ferron.rs").read_text(encoding="utf-8"),
        )
    )
    missing = (menus - menu_labels) | ((titles | descriptions) - labels)
    for path in (ROOT / "crates").glob("*/src/**/*.rs"):
        source = path.read_text(encoding="utf-8")
        if "UiLanguage::label" in source:
            references = literals(r"UiLanguage::label\(\s*_?cx,\s*", source)
            missing.update(references - labels)
        if (
            path.stem.startswith("ferron")
            or "ferron_run" in path.parts
            or "ferron_database" in path.parts
        ):
            production = source.split("#[cfg(test)]")[0]
            references = literals(
                r'(?:language\.translate\(|Label::new\(|Headline::new\(|Tooltip::text\(|Button::new\(\s*"[^"]+",)\s*',
                production,
            )
            missing.update(
                label for label in references - labels if re.search("[A-Za-z]", label)
            )
    for relative in (
        "onboarding/src/onboarding.rs",
        "onboarding/src/basics_page.rs",
        "workspace/src/welcome.rs",
        "zed/src/zed.rs",
    ):
        source = (ROOT / "crates" / relative).read_text(encoding="utf-8")
        if relative != "zed/src/zed.rs":
            for stale in ("Welcome to Zed", "Welcome back to Zed", "VectorName::ZedLogo"):
                if stale in source:
                    raise ValueError(f"Upstream welcome content in {relative}: {stale}")
        references = literals(r"language\.translate\(\s*", source)
        missing.update(references - labels)
    if missing:
        raise ValueError(f"Missing labels: {sorted(missing)}")
    print(
        f"{len(english)} translation keys, {len(menus)} menu labels, {len(titles)} distinct settings titles, {len(descriptions)} descriptions"
    )


if __name__ == "__main__":
    audit()
