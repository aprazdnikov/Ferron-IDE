use crate::memory::input;
use editor::Editor;
use gpui::{Entity, FocusHandle, Focusable, ScrollAnchor, ScrollHandle};
use ui::prelude::*;
pub(crate) struct Stop<C> {
    pub(crate) control: C,
    pub(crate) focus: FocusHandle,
    pub(crate) anchor: ScrollAnchor,
}

pub(crate) struct Route<C> {
    pub(crate) stops: Vec<Stop<C>>,
    pub(crate) previous: Vec<Stop<C>>,
    pub(crate) scroll: ScrollHandle,
}

impl<C> Default for Route<C> {
    fn default() -> Self {
        Self {
            stops: vec![],
            previous: vec![],
            scroll: ScrollHandle::default(),
        }
    }
}
pub(crate) trait Form<C>: Sized + 'static {
    fn activate(&mut self, control: C, window: &mut Window, cx: &mut Context<Self>);
}
impl<C: Clone + PartialEq + 'static> Route<C> {
    pub(crate) fn button<B: Form<C>>(
        &mut self,
        control: C,
        button: Button,
        window: &Window,
        cx: &Context<B>,
    ) -> impl IntoElement + use<C, B> {
        let focus = self
            .previous
            .iter()
            .find(|stop| stop.control == control)
            .map_or_else(|| cx.focus_handle(), |stop| stop.focus.clone());
        let anchor = ScrollAnchor::for_handle(self.scroll.clone());
        let focused = focus.is_focused(window);
        self.stops.push(Stop {
            control: control.clone(),
            focus: focus.clone(),
            anchor: anchor.clone(),
        });
        div()
            .id(("task-control", self.stops.len()))
            .anchor_scroll(Some(anchor))
            .rounded_md()
            .border_1()
            .border_color(if focused {
                cx.theme().colors().border_focused
            } else {
                gpui::transparent_black()
            })
            .child(button.track_focus(&focus).on_click(
                cx.listener(move |this, _, window, cx| this.activate(control.clone(), window, cx)),
            ))
    }

    pub(crate) fn editor(
        &mut self,
        control: C,
        editor: &Entity<Editor>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<C> {
        let focus = editor.focus_handle(cx);
        let anchor = ScrollAnchor::for_handle(self.scroll.clone());
        let focused = focus.contains_focused(window, cx);
        self.stops.push(Stop {
            control,
            focus,
            anchor: anchor.clone(),
        });
        div()
            .flex_1()
            .min_w_0()
            .id(("task-control", self.stops.len()))
            .anchor_scroll(Some(anchor))
            .rounded_md()
            .border_1()
            .border_color(if focused {
                cx.theme().colors().border_focused
            } else {
                gpui::transparent_black()
            })
            .child(input(editor, cx))
    }
}
