//! Pure helpers for inline images and media cards.

use crate::format::strip_formatting;
use hearth_core::preview::Preview;
use regex::Regex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

pub const THUMB_W: u32 = 360;
pub const THUMB_H: u32 = 280;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxSize {
    pub width: u32,
    pub height: u32,
}

/// Scale `w`×`h` down (never up) to fit inside `max_w`×`max_h`, keeping the aspect ratio.
pub fn fit_box_in(w: u32, h: u32, max_w: u32, max_h: u32) -> BoxSize {
    if w == 0 || h == 0 {
        return BoxSize { width: max_w, height: max_h };
    }
    let k = f64::min(1.0, f64::min(max_w as f64 / w as f64, max_h as f64 / h as f64));
    BoxSize { width: ((w as f64 * k).round() as u32).max(1), height: ((h as f64 * k).round() as u32).max(1) }
}

pub fn fit_box(w: u32, h: u32) -> BoxSize {
    fit_box_in(w, h, THUMB_W, THUMB_H)
}

/// The image viewer's zoom: fitted to the window, or a fixed scale with the picture panned
/// (`pan` is how far its centre sits from the view's, in screen pixels).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Zoom {
    /// `None` fits the picture to the view.
    pub scale: Option<f32>,
    pub pan: (f32, f32),
}

const ZOOM_STEPS: [f32; 11] = [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];
const ZOOM_MIN: f32 = 0.1;
const ZOOM_MAX: f32 = 8.0;

impl Zoom {
    /// The scale that fits `img` into `view`, never enlarging.
    pub fn fit_scale(img: (f32, f32), view: (f32, f32)) -> f32 {
        if img.0 <= 0. || img.1 <= 0. {
            return 1.;
        }
        (view.0 / img.0).min(view.1 / img.1).clamp(ZOOM_MIN, 1.)
    }

    pub fn scale(&self, img: (f32, f32), view: (f32, f32)) -> f32 {
        self.scale.unwrap_or_else(|| Zoom::fit_scale(img, view))
    }

    pub fn fitted(&self) -> bool {
        self.scale.is_none()
    }

    /// The next step up from what is on screen.
    pub fn zoom_in(&mut self, img: (f32, f32), view: (f32, f32)) {
        let now = self.scale(img, view);
        let next = ZOOM_STEPS.iter().copied().find(|s| *s > now + 0.001).unwrap_or(ZOOM_MAX);
        self.set(next, img, view);
    }

    pub fn zoom_out(&mut self, img: (f32, f32), view: (f32, f32)) {
        let now = self.scale(img, view);
        let next = ZOOM_STEPS.iter().rev().copied().find(|s| *s < now - 0.001).unwrap_or(ZOOM_MIN);
        self.set(next, img, view);
    }

    /// Scroll-wheel zoom by a factor of the current scale.
    pub fn zoom_by(&mut self, factor: f32, img: (f32, f32), view: (f32, f32)) {
        let now = self.scale(img, view);
        self.set(now * factor, img, view);
    }

    /// Fit to the view and centre.
    pub fn fit(&mut self) {
        *self = Zoom::default();
    }

    /// One image pixel per screen pixel.
    pub fn actual(&mut self, img: (f32, f32), view: (f32, f32)) {
        self.set(1., img, view);
    }

    /// Fit when zoomed, actual size when fitted (a double click).
    pub fn toggle(&mut self, img: (f32, f32), view: (f32, f32)) {
        if self.fitted() {
            self.actual(img, view)
        } else {
            self.fit()
        }
    }

    fn set(&mut self, scale: f32, img: (f32, f32), view: (f32, f32)) {
        self.scale = Some(scale.clamp(ZOOM_MIN, ZOOM_MAX));
        self.pan_by(0., 0., img, view);
    }

    /// Drag the picture, never so far that an edge comes inside the view while it is larger than the view.
    pub fn pan_by(&mut self, dx: f32, dy: f32, img: (f32, f32), view: (f32, f32)) {
        let k = self.scale(img, view);
        let limit = |size: f32, view: f32| ((size * k - view) / 2.).max(0.);
        let (lx, ly) = (limit(img.0, view.0), limit(img.1, view.1));
        self.pan = ((self.pan.0 + dx).clamp(-lx, lx), (self.pan.1 + dy).clamp(-ly, ly));
    }

    /// Whether the picture is larger than the view, so it can be dragged.
    pub fn can_pan(&self, img: (f32, f32), view: (f32, f32)) -> bool {
        let k = self.scale(img, view);
        img.0 * k > view.0 + 0.5 || img.1 * k > view.1 + 0.5
    }

    /// The scale as a percentage, for the toolbar.
    pub fn label(&self, img: (f32, f32), view: (f32, f32)) -> String {
        format!("{}%", (self.scale(img, view) * 100.).round() as i32)
    }
}

/// Messages that mention NSFW/NSFL get their images blurred until clicked.
pub fn is_nsfw(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(^|[^a-z0-9])nsf[wl]([^a-z0-9]|$)").unwrap()).is_match(&strip_formatting(text))
}

pub fn format_bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let units = ["KB", "MB", "GB"];
    let mut v = n as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", units[i])
    } else {
        format!("{} {}", v.round() as u64, units[i])
    }
}

/// The last path segment of a URL, decoded, for naming a file card.
pub fn file_name(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else { return url.to_string() };
    match u.path_segments().and_then(|mut s| s.rfind(|p| !p.is_empty())) {
        Some(last) => percent_encoding::percent_decode_str(last).decode_utf8_lossy().into_owned(),
        None => u.host_str().unwrap_or(url).to_string(),
    }
}

/// "Video · MP4 · 12 MB"
pub fn media_label(p: &Preview) -> String {
    let mime = p.mime.as_deref().unwrap_or("");
    let (kind_part, sub) = mime.split_once('/').unwrap_or((mime, ""));
    let kind = match kind_part {
        "video" => "Video",
        "audio" => "Audio",
        "image" => "Image",
        _ => "File",
    };
    let mut parts = vec![kind.to_string()];
    let sub = sub.strip_prefix("x-").unwrap_or(sub);
    let sub = sub.strip_prefix("vnd.").or_else(|| sub.strip_prefix("x-")).unwrap_or(sub);
    let fmt = sub.split(['+', ';', '.']).next().unwrap_or("");
    if !fmt.is_empty() {
        parts.push(if fmt == "mpeg" && kind_part == "audio" { "MP3".into() } else { fmt.to_uppercase() });
    }
    if let (Some(w), Some(h)) = (p.width, p.height) {
        if w > 0 && h > 0 {
            parts.push(format!("{w}×{h}"));
        }
    }
    if let Some(size) = p.size.filter(|s| *s > 0) {
        parts.push(format_bytes(size));
    }
    parts.join(" · ")
}

/// A map that keeps its most recently used entries within an entry and a
/// byte budget, so cached data URLs can't pile up. Reading an entry counts as
/// using it.
pub struct ByteLru<V> {
    map: std::collections::HashMap<String, Slot<V>>,
    /// Counts uses. Atomic so that a read through `&self` can stamp an entry.
    clock: AtomicU64,
    max_entries: usize,
    max_bytes: usize,
    total: usize,
}

struct Slot<V> {
    value: V,
    bytes: usize,
    used: AtomicU64,
}

impl<V> ByteLru<V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        ByteLru { map: Default::default(), clock: AtomicU64::new(0), max_entries, max_bytes, total: 0 }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.total
    }

    /// Whether `key` is cached. Does not count as a use.
    pub fn has(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    fn now(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        let slot = self.map.get(key)?;
        slot.used.store(self.now(), Ordering::Relaxed);
        Some(&slot.value)
    }

    pub fn set(&mut self, key: &str, value: V, bytes: usize) {
        self.delete(key);
        let used = AtomicU64::new(self.now());
        self.map.insert(key.to_string(), Slot { value, bytes, used });
        self.total += bytes;
        while self.map.len() > 1 && (self.map.len() > self.max_entries || self.total > self.max_bytes) {
            // The entry just set is the newest, so it is never the one to go.
            let Some(oldest) = self.map.iter().min_by_key(|(_, s)| s.used.load(Ordering::Relaxed)).map(|(k, _)| k.clone()) else { break };
            self.delete(&oldest);
        }
    }

    pub fn delete(&mut self, key: &str) {
        if let Some(slot) = self.map.remove(key) {
            self.total -= slot.bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(kind: &str, mime: Option<&str>, size: Option<u64>, w: Option<u32>, h: Option<u32>) -> Preview {
        Preview {
            url: String::new(),
            kind: kind.into(),
            title: None,
            description: None,
            site: None,
            image: None,
            width: w,
            height: h,
            animated: false,
            mime: mime.map(String::from),
            size,
        }
    }

    #[test]
    fn fits_images_inside_the_thumbnail_box_without_upscaling() {
        assert_eq!(fit_box(1920, 1080), BoxSize { width: 360, height: 203 });
        assert_eq!(fit_box(600, 1200), BoxSize { width: 140, height: 280 });
        assert_eq!(fit_box(100, 50), BoxSize { width: 100, height: 50 });
        assert_eq!(fit_box(10000, 1), BoxSize { width: 360, height: 1 });
        assert_eq!(fit_box(0, 0), BoxSize { width: 360, height: 280 });
    }

    #[test]
    fn spots_nsfw_markers_as_words() {
        assert!(is_nsfw("NSFW: https://x.example/a.png"));
        assert!(is_nsfw("(nsfl) look"));
        assert!(is_nsfw("\x02nsfw\x02 pic"));
        assert!(!is_nsfw("https://x.example/unsfwx.png"));
        assert!(!is_nsfw("safe for work"));
    }

    #[test]
    fn describes_files() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(12 * 1024 * 1024), "12 MB");
        assert_eq!(media_label(&preview("media", Some("video/mp4"), Some(3 * 1024 * 1024), None, None)), "Video · MP4 · 3.0 MB");
        assert_eq!(media_label(&preview("media", Some("audio/mpeg"), None, None, None)), "Audio · MP3");
        assert_eq!(media_label(&preview("image", Some("image/png"), Some(2048), Some(800), Some(600))), "Image · PNG · 800×600 · 2.0 KB");
        assert_eq!(file_name("https://up.example/uploads/abc/My%20clip.webm?x=1"), "My clip.webm");
        assert_eq!(file_name("https://up.example/"), "up.example");
    }

    #[test]
    fn bounds_a_cache_by_entries_and_bytes() {
        let mut c = ByteLru::new(3, 100);
        c.set("a", "a", 40);
        c.set("b", "b", 40);
        c.set("c", "c", 40);
        assert!(!c.has("a"));
        assert_eq!(c.bytes(), 80);
        c.set("d", "d", 1);
        c.set("e", "e", 1);
        assert_eq!([c.has("b"), c.has("c"), c.has("d"), c.has("e")], [false, true, true, true]);
        // An entry bigger than the budget still stays, alone.
        c.set("huge", "h", 500);
        assert_eq!(c.len(), 1);
        assert_eq!(c.get("huge"), Some(&"h"));
        c.set("huge", "h2", 10);
        assert_eq!(c.bytes(), 10);
    }

    #[test]
    fn the_viewer_zooms_by_steps_and_keeps_the_picture_in_view() {
        let (img, view) = ((2000., 1000.), (1000., 800.));
        let mut z = Zoom::default();
        assert_eq!(z.scale(img, view), 0.5, "fitted, never enlarged");
        assert!(!z.can_pan(img, view));
        z.zoom_in(img, view);
        assert_eq!(z.scale, Some(0.75));
        z.actual(img, view);
        assert_eq!(z.label(img, view), "100%");
        // At 100% the picture is 2000x1000 in a 1000x800 view: 500 to each side, 100 up and down.
        z.pan_by(-900., 900., img, view);
        assert_eq!(z.pan, (-500., 100.));
        // Zooming out pulls the picture back inside.
        z.zoom_out(img, view);
        assert_eq!(z.scale, Some(0.75));
        assert_eq!(z.pan, (-250., 0.));
        for _ in 0..20 {
            z.zoom_in(img, view);
        }
        assert_eq!(z.scale, Some(8.));
        for _ in 0..20 {
            z.zoom_by(0.5, img, view);
        }
        assert_eq!(z.scale, Some(0.1));
        z.toggle(img, view);
        assert!(z.fitted() && z.pan == (0., 0.));
        z.toggle(img, view);
        assert_eq!(z.scale, Some(1.));
        // A small picture fits at its own size.
        assert_eq!(Zoom::fit_scale((100., 50.), view), 1.);
    }

    #[test]
    fn reading_an_entry_keeps_it_over_ones_set_later_but_not_read() {
        let mut c = ByteLru::new(3, 1000);
        c.set("a", 1, 10);
        c.set("b", 2, 10);
        c.set("c", 3, 10);
        assert_eq!(c.get("a"), Some(&1));
        c.set("d", 4, 10);
        assert_eq!([c.has("a"), c.has("b"), c.has("c"), c.has("d")], [true, false, true, true]);
        // Asking whether it is there is not a use.
        assert!(c.has("c"));
        c.set("e", 5, 10);
        assert_eq!([c.has("a"), c.has("c"), c.has("d"), c.has("e")], [true, false, true, true]);
        // The byte budget evicts by use as well.
        let mut c = ByteLru::new(10, 30);
        c.set("a", 1, 10);
        c.set("b", 2, 10);
        c.set("c", 3, 10);
        c.get("a");
        c.set("d", 4, 15);
        assert_eq!([c.has("a"), c.has("b"), c.has("c"), c.has("d")], [true, false, false, true]);
        assert_eq!(c.bytes(), 25);
    }
}
