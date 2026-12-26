mod live;
pub(crate) use live::OpenReview;

use editor::Editor;
use gpui::{App, Context, Entity, EventEmitter, FocusHandle, Focusable, Window, actions};
use settings::UiLanguage;
use ui::prelude::*;
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

pub fn init(cx: &mut App) {
    live::init(cx);
    #[cfg(feature = "git-context-test")]
    example::init(cx);
}

#[cfg(feature = "git-context-test")]
mod example {
    use super::*;
    use agent_hub::review::{Draft, Side, Snapshot};
    actions!(agent_hub, [ReviewExample]);
    pub(super) fn init(cx: &mut App) {
        cx.observe_new(|workspace: &mut Workspace, _, _| {
            workspace.register_action(|workspace, _: &ReviewExample, window, cx| {
                let review = cx.new(|cx| Review {
                    focus: cx.focus_handle(),
                    attempts: [Snapshot::example(1), Snapshot::example(2)],
                    selected: 0,
                    page: 0,
                    all: false,
                    compare: false,
                    draft: Draft::default(),
                    comment: cx.new(|cx| Editor::single_line(window, cx)),
                    side: Side::After,
                    preview: false,
                });
                workspace.add_item_to_active_pane(Box::new(review), None, true, window, cx);
            });
        })
        .detach();
    }

    struct Review {
        focus: FocusHandle,
        attempts: [Snapshot; 2],
        selected: usize,
        page: usize,
        all: bool,
        compare: bool,
        draft: Draft,
        comment: Entity<Editor>,
        side: Side,
        preview: bool,
    }
    impl EventEmitter<ItemEvent> for Review {}
    impl Focusable for Review {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }
    impl Item for Review {
        type Event = ItemEvent;
        fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
            UiLanguage::label(cx, "Saved result").into()
        }
        fn show_toolbar(&self) -> bool {
            false
        }
    }
    impl Render for Review {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let language = UiLanguage::current(cx);
            let label = move |key: &'static str| language.translate(key);
            let snapshot = &self.attempts[self.selected];
            let mut view = v_flex()
                .id("review")
                .size_full()
                .overflow_y_scroll()
                .track_focus(&self.focus)
                .p_4()
                .gap_3()
                .child(
                    Label::new(label("Local example · not connected to Hub")).color(Color::Warning),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .children(self.attempts.iter().enumerate().map(|(index, attempt)| {
                            Button::new(
                                ("attempt", index),
                                format!(
                                    "{} {} · {} {}",
                                    label("Step"),
                                    attempt.step,
                                    label("Attempt"),
                                    attempt.key.run
                                ),
                            )
                            .toggle_state(index == self.selected)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.selected = index;
                                    this.preview = false;
                                    cx.notify();
                                },
                            ))
                        }))
                        .child(
                            Button::new("compare", label("Compare attempts"))
                                .toggle_state(self.compare)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.compare = !this.compare;
                                    this.page = 1;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    h_flex().gap_2().children(
                        [
                            "Result summary",
                            "Result changes",
                            "Result checks",
                            "Saved files",
                            "Run history",
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, text)| {
                            Button::new(("page", index), label(text))
                                .toggle_state(index == self.page)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.page = index;
                                    cx.notify();
                                }))
                        }),
                    ),
                )
                .child(Label::new(format!(
                    "{} · {} · {} · {}",
                    snapshot.key.snapshot, snapshot.time, snapshot.mode, snapshot.root
                )))
                .child(Label::new(format!(
                    "{}: {} · {} · {}",
                    label("Base source"),
                    snapshot.base.as_deref().unwrap_or("—"),
                    snapshot.branch,
                    snapshot.sha
                )));
            if self.page == 1 {
                view = view.child(
                    h_flex().children(["Run delta", "All changes"].into_iter().enumerate().map(
                        |(index, text)| {
                            Button::new(("mode", index), label(text))
                                .toggle_state(self.all == (index == 1))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.all = index == 1;
                                    cx.notify();
                                }))
                        },
                    )),
                );
            }
            for attempt in &self.attempts {
                if self.page != 4
                    && !(self.page == 1 && self.compare)
                    && attempt.key != snapshot.key
                {
                    continue;
                }
                let content = match self.page {
                    0 => attempt.summary.clone(),
                    1 => if self.all {
                        &attempt.all
                    } else {
                        &attempt.delta
                    }
                    .clone()
                    .unwrap_or_else(|| label("Snapshot data unavailable").into()),
                    2 => attempt.checks.join("\n"),
                    3 => attempt
                        .files
                        .iter()
                        .map(|file| {
                            format!("{}\n{}", file.path, file.after.as_deref().unwrap_or("—"))
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => format!("{} · {}", attempt.time, attempt.summary),
                };
                view = view.child(
                    v_flex()
                        .p_3()
                        .bg(cx.theme().colors().element_background)
                        .child(Label::new(attempt.key.snapshot.clone()).color(Color::Muted))
                        .children(content.lines().map(|line| Label::new(line.to_owned()))),
                );
            }
            if self.page == 1 && !self.all && !self.compare {
                view = view.child(
                    h_flex()
                        .gap_2()
                        .children(
                            [(Side::Before, "Before"), (Side::After, "After")]
                                .into_iter()
                                .map(|(side, text)| {
                                    Button::new(text, label(text))
                                        .toggle_state(self.side == side)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.side = side;
                                            cx.notify();
                                        }))
                                }),
                        )
                        .child(div().flex_1().child(self.comment.clone()))
                        .child(
                            Button::new("note", label("Add comment")).on_click(cx.listener(
                                |this, _, window, cx| {
                                    let text = this.comment.read(cx).text(cx);
                                    if this
                                        .draft
                                        .add(&this.attempts[this.selected], 0, this.side, 1, &text)
                                        .is_ok()
                                    {
                                        this.comment.update(cx, |editor, cx| {
                                            editor.set_text("", window, cx)
                                        });
                                        this.preview = false;
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                        .child(Button::new("packet", label("Review comments")).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.preview = true;
                                cx.notify();
                            }),
                        )),
                );
                if let Ok(packet) = self.draft.preview(snapshot) {
                    for note in packet.comments {
                        view = view.child(Label::new(format!(
                            "{}:{} {} · {} · {}",
                            note.path,
                            note.line,
                            label(if note.side == Side::Before {
                                "Before"
                            } else {
                                "After"
                            }),
                            note.excerpt,
                            note.text
                        )));
                    }
                    if self.preview {
                        view =
                            view.child(Label::new(label("Local example · not connected to Hub")));
                    }
                }
            }
            view
        }
    }
}
