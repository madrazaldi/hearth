//! The image viewer: click an inline image to see it at full size. The wheel,
//! the plus, minus and 0 keys and a double click zoom; a zoomed picture is
//! dragged to pan.
//! Escape and the close button come from the dialog.

use super::avatar::icon;
use super::data::*;
use super::messages::fit;
use super::prelude::*;
use super::theme::{HearthTheme as _, MONO};
use super::widgets::icon_button;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::tooltip::Tooltip;
use hearth_model::media::{Zoom, file_name};

/// What a toolbar button does to the viewer.
type Tool = dyn Fn(&mut Lightbox, &mut Window, &mut Context<Lightbox>);

pub struct Lightbox {
    url: String,
    image: ImageView,
    dispatch: Dispatch,
    zoom: Zoom,
    /// Where the last drag event was, while the picture is being dragged.
    drag: Option<Point<Pixels>>,
    focus: FocusHandle,
}

/// The room the picture has on a window of `viewport` size.
fn room(viewport: Size<Pixels>) -> (f32, f32) {
    (viewport.width.as_f32() - 120., viewport.height.as_f32() - 220.)
}

impl Lightbox {
    pub fn new(url: String, image: ImageView, dispatch: Dispatch, cx: &mut Context<Self>) -> Self {
        Lightbox { url, image, dispatch, zoom: Zoom::default(), drag: None, focus: cx.focus_handle() }
    }

    /// The dialog width that fits this image on a window of `viewport` width.
    pub fn width(image: &ImageView, viewport: Size<Pixels>) -> f32 {
        let (w, h) = room(viewport);
        let (w, _) = fit(image.width, image.height, w, h);
        (w + 21.).max(420.)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    /// The zoom on screen (tests).
    pub fn zoom(&self) -> Zoom {
        self.zoom
    }

    fn img(&self) -> (f32, f32) {
        (self.image.width.max(1.), self.image.height.max(1.))
    }

    /// The frame the picture is shown in: its fitted size, but never so small that zooming has no room.
    fn frame(&self, window: &Window) -> (f32, f32) {
        let (rw, rh) = room(window.viewport_size());
        let (w, h) = fit(self.image.width, self.image.height, rw, rh);
        (w.max(399.), h.max(240.).min(rh.max(240.)))
    }

    fn change(&mut self, window: &Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Zoom, (f32, f32), (f32, f32))) {
        let (img, view) = (self.img(), self.frame(window));
        f(&mut self.zoom, img, view);
        cx.notify();
    }

    fn key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.platform || k.modifiers.control || k.modifiers.alt {
            return;
        }
        match k.key_char.as_deref().unwrap_or(k.key.as_str()) {
            "+" | "=" => self.change(window, cx, |z, i, v| z.zoom_in(i, v)),
            "-" | "_" => self.change(window, cx, |z, i, v| z.zoom_out(i, v)),
            "0" => self.change(window, cx, |z, _, _| z.fit()),
            "1" => self.change(window, cx, |z, i, v| z.actual(i, v)),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for Lightbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.hearth().clone();
        let (size, view) = (self.img(), self.frame(window));
        let k = self.zoom.scale(size, view);
        let (w, h) = (size.0 * k, size.1 * k);
        let (left, top) = ((view.0 - w) / 2. + self.zoom.pan.0, (view.1 - h) / 2. + self.zoom.pan.1);
        let can_pan = self.zoom.can_pan(size, view);
        let has_bytes = matches!(self.image.src, ImageSource::Image(_));
        let (url, d) = (self.url.clone(), self.dispatch.clone());
        let (muted, hover) = (p.muted_foreground, p.muted);
        let this = cx.entity();
        let tool = |id: &'static str, name: &'static str, tip: &'static str, f: Box<Tool>| {
            let this = this.clone();
            icon_button(id, name, (28., 15.), muted, hover, Some(tip), move |w, cx| this.update(cx, |l, cx| f(l, w, cx)))
        };
        let action = |id: &'static str, name: &'static str, tip: &'static str, a: UiAction| {
            let d = d.clone();
            icon_button(id, name, (28., 15.), muted, hover, Some(tip), move |w, cx| d(a.clone(), w, cx))
        };
        v_flex()
            .w_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.key(ev, window, cx)))
            .child(
                h_flex()
                    .h(px(42.))
                    .flex_none()
                    .gap(px(4.))
                    .items_center()
                    .pl(px(14.))
                    .pr(px(52.))
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(7.))
                            .items_baseline()
                            .child(div().truncate().text_size(px(12.25)).font_weight(FontWeight::MEDIUM).child(file_name(&self.url)))
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(MONO)
                                    .text_size(px(10.5))
                                    .text_color(p.muted_foreground)
                                    .child(format!("{}×{}", self.image.width as u32, self.image.height as u32)),
                            ),
                    )
                    .child(tool("lightbox-zoom-out", "zoom-out", "Zoom out (-)", Box::new(|l, w, cx| l.change(w, cx, |z, i, v| z.zoom_out(i, v)))))
                    .child(
                        div()
                            .id("lightbox-zoom")
                            .w(px(46.))
                            .text_center()
                            .font_family(MONO)
                            .text_size(px(11.))
                            .text_color(p.muted_foreground)
                            .cursor_pointer()
                            .tooltip(|w, cx| Tooltip::new("Fit (0) or actual size (1)").build(w, cx))
                            .on_click(cx.listener(|l, _, w, cx| l.change(w, cx, |z, i, v| z.toggle(i, v))))
                            .child(self.zoom.label(size, view)),
                    )
                    .child(tool("lightbox-zoom-in", "zoom-in", "Zoom in (+)", Box::new(|l, w, cx| l.change(w, cx, |z, i, v| z.zoom_in(i, v)))))
                    .when(has_bytes, |d| {
                        d.child(action("lightbox-copy", "copy", "Copy image", UiAction::CopyImage)).child(action(
                            "lightbox-save",
                            "download",
                            "Save image…",
                            UiAction::SaveImage,
                        ))
                    })
                    .child(
                        Button::new("lightbox-open")
                            .ml(px(4.))
                            .small()
                            .outline()
                            .icon(icon("external-link", 14., p.foreground))
                            .label("Open in browser")
                            .on_click(move |_, w, cx| d(UiAction::OpenUrl(url.clone()), w, cx)),
                    ),
            )
            .child(
                div().flex().items_center().justify_center().p(px(10.5)).bg(p.muted.opacity(0.3)).child(
                    div()
                        .id("lightbox-frame")
                        .debug_selector(|| "lightbox-frame".into())
                        .relative()
                        .w(px(view.0))
                        .h(px(view.1))
                        .overflow_hidden()
                        .rounded(px(6.75))
                        .when(can_pan, |d| d.cursor(if self.drag.is_some() { CursorStyle::ClosedHand } else { CursorStyle::OpenHand }))
                        .on_scroll(cx.listener(|l, ev: &ScrollEvent, w, cx| {
                            let dy = ev.delta.pixel_delta(px(20.)).y.as_f32();
                            if dy != 0. {
                                l.change(w, cx, |z, i, v| z.zoom_by((1. + dy / 300.).clamp(0.5, 2.), i, v));
                                cx.stop_propagation();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|l, ev: &MouseDownEvent, w, cx| {
                                if ev.click_count == 2 {
                                    l.change(w, cx, |z, i, v| z.toggle(i, v));
                                } else {
                                    l.drag = Some(ev.position);
                                }
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|l, _, _, cx| {
                                l.drag = None;
                                cx.notify();
                            }),
                        )
                        .on_mouse_move(cx.listener(|l, ev: &MouseMoveEvent, w, cx| {
                            let Some(from) = l.drag else { return };
                            if ev.pressed_button != Some(MouseButton::Left) {
                                l.drag = None;
                                return;
                            }
                            let delta = ev.position - from;
                            l.drag = Some(ev.position);
                            l.change(w, cx, |z, i, v| z.pan_by(delta.x.as_f32(), delta.y.as_f32(), i, v));
                        }))
                        .child(img(self.image.src.clone()).absolute().left(px(left)).top(px(top)).w(px(w)).h(px(h)).object_fit(ObjectFit::Fill)),
                ),
            )
    }
}
