use super::{Color, Icon, IconSource, Transformation};
use gpui::{App, Hsla, rgb};
use theme::{ActiveTheme, DEFAULT_ICON_THEME_NAME, GlobalTheme};

pub(super) enum FileStyle {
    Tint(Hsla),
    Artwork(&'static str),
}

pub(super) fn resolve(icon: &Icon, cx: &App) -> Option<FileStyle> {
    let source = &icon.source;
    let IconSource::Embedded(path) = source else {
        return None;
    };
    let language = path
        .strip_prefix("icons/file_icons/")?
        .strip_suffix(".svg")?;
    if !matches!(icon.color, Color::Default | Color::Muted)
        || GlobalTheme::icon_theme(cx).name.as_ref() != DEFAULT_ICON_THEME_NAME
    {
        return None;
    }
    if !crate::studio::enabled(cx) {
        return None;
    }
    if icon.transformation == Transformation::default()
        && icon.rotation_period.is_none()
        && icon.group_hover_color.is_none()
    {
        let artwork = match language {
            "python" => Some("icons/ferron/python.svg"),
            "java" => Some("icons/ferron/java.svg"),
            "kotlin" => Some("icons/ferron/kotlin.svg"),
            "typescript" => Some("icons/ferron/typescript.svg"),
            "javascript" => Some("icons/ferron/javascript.svg"),
            _ => None,
        };
        if let Some(path) = artwork {
            return Some(FileStyle::Artwork(path));
        }
    }
    let (dark, light) = match language {
        "python" => (0xf3c65a, 0x306998),
        "rust" => (0xe89c76, 0x9b4422),
        "typescript" => (0x62aaf4, 0x2366ab),
        "javascript" => (0xeac855, 0x896600),
        "java" => (0xf18070, 0xb43930),
        "kotlin" => (0xb58cf6, 0x743cbe),
        "react" => (0x62c5e8, 0x167895),
        "vue" => (0x62bf96, 0x207553),
        "html" => (0xef936b, 0xb54e25),
        "css" => (0x88aaff, 0x405eac),
        "database" => (0x74bedb, 0x206b8e),
        "docker" => (0x61adf7, 0x196ab4),
        "yaml" => (0xcf94dc, 0x8c469e),
        "toml" => (0xe19a77, 0x974622),
        "terminal" => (0x82bd83, 0x367644),
        "git" => (0xe88973, 0xb04731),
        "book" => (0x8faad6, 0x426496),
        "go" => (0x53c8d6, 0x007583),
        _ => return None,
    };
    match cx.theme().name.as_ref() {
        "Ferron Studio Dark" => Some(FileStyle::Tint(rgb(dark).into())),
        "Ferron Studio Light" => Some(FileStyle::Tint(rgb(light).into())),
        _ => None,
    }
}
