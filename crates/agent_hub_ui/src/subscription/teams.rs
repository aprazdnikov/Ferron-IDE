use settings::UiLanguage;
use ui::prelude::*;

pub(super) fn overview(cx: &App) -> impl IntoElement {
    let label = |text| UiLanguage::label(cx, text);
    v_flex()
        .gap_2()
        .child(Label::new(label("Team execution · Alpha")).color(Color::Warning))
        .child(Label::new(label("Team plans and repository selection require Hub IPC 1.8. Individual tasks are still available.")).size(LabelSize::Small))
}
