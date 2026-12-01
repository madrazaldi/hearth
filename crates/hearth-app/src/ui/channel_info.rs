//! The channel info drawer, in place of the member list: topic and who set it,
//! modes, member count, the ban list and the channel's link.

use super::avatar::icon;
use super::data::*;
use super::members::WIDTH;
use super::prelude::*;
use super::rich_text::plain;
use super::theme::{HearthTheme as _, MONO, Palette};
use super::widgets::icon_button;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use hearth_model::channel_info::ChannelDetails;

#[derive(IntoElement)]
pub struct ChannelInfo {
    view: ChannelDetails,
    dispatch: Dispatch,
}

impl ChannelInfo {
    pub fn new(view: ChannelDetails, dispatch: Dispatch) -> Self {
        ChannelInfo { view, dispatch }
    }
}

fn section(title: &str, p: &Palette) -> Div {
    div().pt(px(14.)).pb(px(5.)).text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(p.muted_foreground.opacity(0.8)).child(title.to_uppercase())
}

impl RenderOnce for ChannelInfo {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = cx.hearth().clone();
        let ChannelInfo { view: v, dispatch } = self;
        let muted = p.muted_foreground;
        let close = dispatch.clone();
        let mut body = v_flex().px(px(14.)).pb(px(14.));

        body = body.child(section("Topic", &p)).child(if v.topic.is_empty() {
            div().text_size(px(13.)).text_color(muted).child("No topic").into_any_element()
        } else {
            div().text_size(px(13.)).line_height(relative(1.45)).child(plain(&v.topic)).into_any_element()
        });
        body = body.children(v.topic_note.clone().map(|n| div().mt(px(4.)).text_size(px(11.5)).text_color(muted).child(n)));

        body = body
            .child(section("Modes", &p))
            .child(div().font_family(MONO).text_size(px(12.5)).child(if v.modes.is_empty() { "none".to_string() } else { v.modes.clone() }))
            .children(v.mode_notes.iter().map(|n| div().mt(px(2.)).text_size(px(12.)).text_color(muted).child(n.clone())));

        body = body.child(section("Members", &p)).child(div().text_size(px(13.)).child(format!(
            "{} {}",
            v.members,
            if v.members == 1 { "person" } else { "people" }
        )));

        let refresh = dispatch.clone();
        body = body
            .child(
                h_flex().justify_between().items_center().child(section(&format!("Bans \u{b7} {}", v.bans.len()), &p)).child(
                    Button::new("info-banlist")
                        .xsmall()
                        .ghost()
                        .icon(icon("refresh-cw", 12., muted))
                        .label("Ask the server")
                        .on_click(move |_, w, cx| refresh(UiAction::BanList, w, cx)),
                ),
            )
            .when(v.bans.is_empty(), |d| d.child(div().text_size(px(12.)).text_color(muted).child("None known")))
            .children(v.bans.iter().enumerate().map(|(i, b)| {
                let d = dispatch.clone();
                let mask = b.mask.clone();
                h_flex()
                    .py(px(3.))
                    .gap(px(6.))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().font_family(MONO).text_size(px(11.5)).child(b.mask.clone()))
                            .when(!b.note.is_empty(), |d| d.child(div().truncate().text_size(px(11.)).text_color(muted).child(b.note.clone()))),
                    )
                    .when(v.can_moderate, |row| {
                        row.child(icon_button(("unban", i), "x", (22., 12.), muted, p.muted, Some("Remove ban"), move |w, cx| {
                            d(UiAction::Unban(mask.clone()), w, cx)
                        }))
                    })
            }));

        if let Some(url) = v.url.clone() {
            let d = dispatch.clone();
            body = body.child(section("Link", &p)).child(
                h_flex().gap(px(6.)).items_center().child(div().flex_1().min_w_0().truncate().font_family(MONO).text_size(px(11.5)).child(url.clone())).child(
                    icon_button("info-copy-url", "copy", (24., 13.), muted, p.muted, Some("Copy link"), move |w, cx| d(UiAction::CopyText(url.clone()), w, cx)),
                ),
            );
        }

        v_flex()
            .id("channel-info")
            .debug_selector(|| "channel-info".into())
            .w(px(WIDTH))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .flex_none()
                    .h(px(40.))
                    .pl(px(14.))
                    .pr(px(8.))
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.border)
                    .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(v.name.clone()))
                    .child(icon_button("info-close", "x", (26., 14.), muted, p.muted, Some("Close channel info"), move |w, cx| {
                        close(UiAction::ToggleChannelInfo, w, cx)
                    })),
            )
            .child(div().id("channel-info-scroll").flex_1().min_h_0().overflow_y_scroll().child(body))
    }
}
