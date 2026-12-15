use super::{DatabasePanel, Structure, StructureView};
use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, point};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use ui::{Tooltip, prelude::*};

type Object = (String, String);
const WIDTH: f32 = 180.;
const HEADER: f32 = 32.;
const ROW: f32 = 24.;

#[derive(Deserialize)]
pub(super) struct Edge {
    other: Object,
    outgoing: bool,
    pairs: Vec<(String, Option<String>)>,
}

#[derive(Default)]
pub(super) struct Diagram {
    zoom_steps: i32,
    pan: Point<Pixels>,
    offsets: BTreeMap<Object, Point<Pixels>>,
    drag: Option<(Option<Object>, Point<Pixels>)>,
}

struct Card<'a> {
    object: &'a Object,
    columns: &'a [(String, String)],
    origin: Point<Pixels>,
    foreign: BTreeSet<&'a str>,
}

impl Card<'_> {
    fn port(&self, column: Option<&str>, scale: f32) -> Pixels {
        let y = column
            .and_then(|name| self.columns.iter().position(|(field, _)| field == name))
            .map_or(HEADER / 2., |index| HEADER + ROW * (index as f32 + 0.5));
        self.origin.y + px(y * scale)
    }
}

impl DatabasePanel {
    fn diagram_action(&mut self, cx: &mut Context<Self>, action: impl FnOnce(&mut Diagram)) {
        if let Some(view) = &mut self.structure {
            action(&mut view.diagram);
            cx.notify()
        }
    }

    pub(super) fn diagram(
        &self,
        view: &StructureView,
        data: &Structure,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = &view.diagram;
        let scale = 1. + state.zoom_steps as f32 * 0.1;
        let width = px(WIDTH * scale);
        let mut cards = BTreeMap::new();
        let mut top = 18.;
        for object in std::iter::once(&view.object).chain(data.edges.iter().map(|edge| &edge.other))
        {
            if cards.contains_key(object) {
                continue;
            }
            let columns = self
                .schemas
                .get(&object.0)
                .and_then(|tables| tables.get(&object.1))
                .map_or(&[][..], |table| table.columns.as_slice());
            let base = if object == &view.object {
                point(px(12.), px(54.))
            } else {
                let base = point(px(244.), px(top));
                top += HEADER + ROW * columns.len() as f32 + 36.;
                base
            };
            let origin =
                state.pan + (base + state.offsets.get(object).copied().unwrap_or_default()) * scale;
            cards.insert(
                object,
                Card {
                    object,
                    columns,
                    origin,
                    foreign: BTreeSet::new(),
                },
            );
        }
        let accent = cx.theme().colors().text_accent;
        let mut surface = div()
            .id("er-surface")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(cx.theme().colors().editor_background)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.diagram_action(cx, |diagram| diagram.drag = Some((None, event.position)))
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if !event.dragging()
                    || this
                        .structure
                        .as_ref()
                        .is_none_or(|view| view.diagram.drag.is_none())
                {
                    return;
                }
                this.diagram_action(cx, |diagram| {
                    if let Some((object, last)) = &mut diagram.drag {
                        let delta = event.position - *last;
                        *last = event.position;
                        if let Some(object) = object {
                            let offset = diagram.offsets.entry(object.clone()).or_default();
                            *offset = *offset + delta * (1. / scale);
                        } else {
                            diagram.pan = diagram.pan + delta
                        }
                    }
                })
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.diagram_action(cx, |diagram| diagram.drag = None)
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.diagram_action(cx, |diagram| diagram.drag = None)
                }),
            );
        let segment = |x: Pixels, y: Pixels, end_x: Pixels, end_y: Pixels| {
            div()
                .absolute()
                .left(x.min(end_x))
                .top(y.min(end_y))
                .w((x - end_x).abs() + px(1.5))
                .h((y - end_y).abs() + px(1.5))
                .bg(accent)
        };
        for edge in &data.edges {
            let (from, to) = if edge.outgoing {
                (&view.object, &edge.other)
            } else {
                (&edge.other, &view.object)
            };
            if let Some(card) = cards.get_mut(from) {
                card.foreign
                    .extend(edge.pairs.iter().map(|(name, _)| name.as_str()));
            }
            let (Some(source), Some(target)) = (cards.get(from), cards.get(to)) else {
                continue;
            };
            let right = source.origin.x <= target.origin.x;
            let same_side = (source.origin.x - target.origin.x).abs() < width + px(22.);
            let x = source.origin.x + if right || same_side { width } else { px(0.) };
            let end = target.origin.x + if !right || same_side { width } else { px(0.) };
            for (index, (local, remote)) in edge.pairs.iter().enumerate() {
                let y = source.port(Some(local), scale);
                let dest = target.port(remote.as_deref(), scale);
                let bend = if same_side {
                    x.max(end) + px(18.)
                } else {
                    (x + end) * 0.5
                } + px(index as f32 * 5.);
                surface = surface
                    .child(segment(x, y, bend, y))
                    .child(segment(bend, y, bend, dest))
                    .child(segment(bend, dest, end, dest))
                    .child(
                        div()
                            .absolute()
                            .left(
                                end + if right && !same_side {
                                    px(-12.)
                                } else {
                                    px(1.)
                                },
                            )
                            .top(dest - px(9.))
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(accent)
                            .child(if right && !same_side { "▶" } else { "◀" }),
                    );
            }
        }
        for (index, card) in cards.values().enumerate() {
            let object = card.object.clone();
            let open = object.clone();
            let title = format!("{}.{}", object.0, object.1);
            let mut node = v_flex()
                .absolute()
                .left(card.origin.x)
                .top(card.origin.y)
                .w(width)
                .bg(cx.theme().colors().panel_background)
                .rounded_md()
                .overflow_hidden()
                .border_1()
                .border_color(if card.object == &view.object {
                    accent
                } else {
                    cx.theme().colors().border
                })
                .child(
                    h_flex()
                        .h(px(HEADER * scale))
                        .bg(cx.theme().colors().element_selected)
                        .px_1()
                        .child(
                            div()
                                .id(("drag-table", index))
                                .flex_1()
                                .min_w_0()
                                .cursor_move()
                                .truncate()
                                .text_size(px(13. * scale))
                                .child(title.clone())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.diagram_action(cx, |diagram| {
                                            diagram.drag =
                                                Some((Some(object.clone()), event.position))
                                        })
                                    }),
                                ),
                        )
                        .child(
                            IconButton::new(("open-object", index), IconName::ListTree)
                                .tooltip(Tooltip::text(
                                    settings::UiLanguage::label(cx, "Open {table}")
                                        .replace("{table}", &title),
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.inspect(open.clone(), 0, cx)
                                })),
                        ),
                );
            for (name, datatype) in card.columns {
                let foreign = card.foreign.contains(name.as_str());
                node = node.child(
                    h_flex()
                        .h(px(ROW * scale))
                        .px_1()
                        .gap_1()
                        .text_size(px(12. * scale))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if foreign {
                                    accent
                                } else {
                                    cx.theme().colors().text
                                })
                                .child(if foreign {
                                    format!("FK  {name}")
                                } else {
                                    name.clone()
                                }),
                        )
                        .child(
                            div()
                                .max_w(width * 0.52)
                                .truncate()
                                .text_color(cx.theme().colors().text_muted)
                                .child(datatype.clone()),
                        ),
                );
            }
            if card.columns.is_empty() {
                node = node.child(
                    Label::new(settings::UiLanguage::label(cx, "No columns loaded"))
                        .color(Color::Muted),
                )
            }
            surface = surface.child(node);
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .p_1()
                    .gap_1()
                    .child(
                        Label::new(
                            settings::UiLanguage::label(cx, "Tables {tables} · Links {links}")
                                .replace("{tables}", &cards.len().to_string())
                                .replace("{links}", &data.edges.len().to_string()),
                        )
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("zoom-out", "−")
                            .disabled(state.zoom_steps <= -4)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.diagram_action(cx, |diagram| diagram.zoom_steps -= 1)
                            })),
                    )
                    .child(
                        Label::new(format!("{}%", 100 + 10 * state.zoom_steps))
                            .size(LabelSize::Small),
                    )
                    .child(
                        Button::new("zoom-in", "+")
                            .disabled(state.zoom_steps >= 6)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.diagram_action(cx, |diagram| diagram.zoom_steps += 1)
                            })),
                    )
                    .child(
                        Button::new("reset-er", settings::UiLanguage::label(cx, "Reset")).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.diagram_action(cx, |diagram| *diagram = Diagram::default())
                            }),
                        ),
                    ),
            )
            .child(surface)
            .child(
                div().p_2().child(
                    Label::new(settings::UiLanguage::label(
                        cx,
                        "Drag headers or background · FK → referenced column",
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                ),
            )
    }
}
