use super::{Color, IconSource};
use gpui::{App, Hsla, rgb};
use theme::{ActiveTheme, DEFAULT_ICON_THEME_NAME, GlobalTheme};

pub(super) fn resolve(source: &IconSource, color: Color, cx: &App) -> Option<Hsla> {
    let IconSource::Embedded(path) = source else {
        return None;
    };
    let language = path
        .strip_prefix("icons/file_icons/")?
        .strip_suffix(".svg")?;
    if !matches!(color, Color::Default | Color::Muted)
        || GlobalTheme::icon_theme(cx).name.as_ref() != DEFAULT_ICON_THEME_NAME
    {
        return None;
    }
    let (dark, light) = match language {
        "python" => (0xf3c65a, 0x306998),
        "rust" => (0xe89c76, 0x9b4422),
        "typescript" => (0x62aaf4, 0x2366ab),
        "javascript" => (0xeac855, 0x896600),
        "java" => (0xf18070, 0xb43930),
        "kotlin" => (0xb58cf6, 0x743cbe),
        "go" => (0x53c8d6, 0x007583),
        _ => return None,
    };
    match cx.theme().name.as_ref() {
        "Ferron Studio Dark" => Some(rgb(dark).into()),
        "Ferron Studio Light" => Some(rgb(light).into()),
        _ => None,
    }
}
