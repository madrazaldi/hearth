//! The emoji picker (a searchable grid from the bundled shortcode table) and
//! the mIRC colour swatches, for the composer and for reactions.

use super::controls::search_box;
use super::prelude::*;
use super::theme::{HearthTheme as _, Palette};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use hearth_model::emoji::search_emoji;
use hearth_model::format::{Color, IRC_COLOR_NAMES};
use std::rc::Rc;

/// What a pick does: insert into the composer, or react to a message.
pub type OnPick = Rc<dyn Fn(&'static str, &mut Window, &mut App)>;
/// What a colour swatch does with its mIRC number.
pub type OnColor = Rc<dyn Fn(u8, &mut Window, &mut App)>;

const COLUMNS: usize = 9;
const CELL: f32 = 34.;
/// Enough to scroll through without laying out the whole table.
const SHOWN: usize = 9 * 24;

pub struct EmojiPicker {
    search: Entity<InputState>,
    on_pick: OnPick,
    _sub: Subscription,
}

impl EmojiPicker {
    pub fn new(on_pick: OnPick, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search emoji"));
        let sub = cx.subscribe(&search, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        EmojiPicker { search, on_pick, _sub: sub }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Give the search field the keyboard unless it has it (the popover renders this every frame).
    pub fn focus_once(&self, window: &mut Window, cx: &mut App) {
        if !self.search.read(cx).focus_handle(cx).is_focused(window) {
            self.focus(window, cx);
        }
    }
}

impl Render for EmojiPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.hearth().clone();
        let q = self.search.read(cx).value().trim().trim_matches(':').to_lowercase();
        let found = search_emoji(&q, SHOWN);
        let hover = p.muted;
        let grid = if found.is_empty() {
            div().p(px(14.)).text_size(px(12.5)).text_color(p.muted_foreground).child("No emoji match").into_any_element()
        } else {
            v_flex()
                .children(found.chunks(COLUMNS).enumerate().map(|(r, row)| {
                    h_flex().children(row.iter().enumerate().map(|(c, e)| {
                        let (on_pick, ch, name) = (self.on_pick.clone(), e.ch, e.name);
                        let i = r * COLUMNS + c;
                        div()
                            .id(("emoji", i))
                            .debug_selector(move || format!("emoji-{i}"))
                            .size(px(CELL))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.75))
                            .text_size(px(19.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(move |w, cx| Tooltip::new(format!(":{name}:")).build(w, cx))
                            .on_click(move |_, w, cx| on_pick(ch, w, cx))
                            .child(ch)
                    }))
                }))
                .into_any_element()
        };
        v_flex()
            .w(px(COLUMNS as f32 * CELL + 16.))
            .gap(px(6.))
            .child(search_box(&self.search, None, &p))
            .child(div().id("emoji-grid").h(px(CELL * 6.)).overflow_y_scroll().child(grid))
    }
}

/// The 16 basic mIRC colours as swatches, as the current theme draws them.
pub fn color_grid(p: &Palette, on_pick: OnColor) -> Div {
    let border = p.border;
    v_flex().gap(px(6.)).child(div().text_size(px(11.)).text_color(p.muted_foreground).child("Text colour (select text first to colour it)")).child(
        h_flex().w(px(8. * 30.)).flex_wrap().children((0..16u8).map(|n| {
            let on_pick = on_pick.clone();
            let name = IRC_COLOR_NAMES[n as usize];
            div()
                .id(("color", n as usize))
                .debug_selector(move || format!("color-{n}"))
                .size(px(30.))
                .p(px(3.))
                .cursor_pointer()
                .tooltip(move |w, cx| Tooltip::new(format!("{name} ({n:02})")).build(w, cx))
                .on_click(move |_, w, cx| on_pick(n, w, cx))
                .child(div().size_full().rounded(px(6.)).border_1().border_color(border).bg(p.irc_color(Color::Palette(n))))
        })),
    )
}
