//! The mentions panel (Cmd/Ctrl+Shift+A): the messages that highlighted you in
//! any buffer, newest first. The model gathers them; a click jumps there.

use super::avatar::{Avatar, dot};
use super::data::*;
use super::prelude::*;
use super::theme::{HearthTheme as _, MONO, nick_hue};
use crate::host::{hearth, host};

pub struct MentionsPanel {
    dispatch: Dispatch,
    _observe: Subscription,
}

impl MentionsPanel {
    pub fn new(dispatch: Dispatch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe_in(&hearth(cx), window, |_, _, _, cx| cx.notify());
        MentionsPanel { dispatch, _observe: observe }
    }
}

impl Render for MentionsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.hearth().clone();
        let rows = host(cx).app.mentions();
        let max_h = window.viewport_size().height.as_f32() * 0.6;
        let list = if rows.is_empty() {
            div()
                .p(px(21.))
                .text_size(px(13.))
                .text_color(p.muted_foreground)
                .child("No mentions yet. Messages that mention you show up here.")
                .into_any_element()
        } else {
            v_flex()
                .id("mentions-list")
                .max_h(px(max_h))
                .overflow_y_scroll()
                .py(px(4.))
                .children(rows.into_iter().enumerate().map(|(i, r)| {
                    let d = self.dispatch.clone();
                    let hover = p.muted.opacity(0.6);
                    let row = r.clone();
                    h_flex()
                        .id(("mention", i))
                        .debug_selector(move || format!("mention-{i}"))
                        .px(px(14.))
                        .py(px(8.))
                        .gap(px(10.))
                        .items_start()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(move |_, w, cx| d(UiAction::OpenMention(row.clone()), w, cx))
                        .child(div().pt(px(2.)).child(Avatar::new(r.nick.clone(), 28.)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .gap(px(7.))
                                        .items_baseline()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.nick(nick_hue(&r.nick)))
                                                .child(r.nick.clone()),
                                        )
                                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(p.muted_foreground).child(r.place.clone()))
                                        .child(div().flex_1())
                                        .when(r.unread, |d| d.child(dot(7., p.brand, None)))
                                        .child(div().flex_none().font_family(MONO).text_size(px(10.5)).text_color(p.muted_foreground).child(r.when.clone())),
                                )
                                .child(div().text_size(px(13.)).line_clamp(2).child(r.text.clone())),
                        )
                }))
                .into_any_element()
        };
        v_flex()
            .w_full()
            .child(
                v_flex()
                    .px(px(21.))
                    .py(px(14.))
                    .gap(px(3.5))
                    .border_b_1()
                    .border_color(p.border)
                    .child(div().text_size(px(15.75)).font_weight(FontWeight::SEMIBOLD).child("Mentions"))
                    .child(div().text_size(px(12.25)).text_color(p.muted_foreground).child("Recent messages that mention you, in every buffer.")),
            )
            .child(list)
    }
}
