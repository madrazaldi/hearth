//! The main window's size, place and maximized state, kept across restarts and across
//! close-to-tray (which closes the window on Windows and Linux). GPUI reports bounds in the
//! terms it takes them back in, relative to a display, so the display goes with them.

use gpui_kit::{App, Bounds, DisplayId, Pixels, Size, Window, WindowBounds, point, px, size};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Saved {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    maximized: bool,
    /// The display's UUID, where the platform has one.
    display: Option<String>,
}

impl Saved {
    fn of(bounds: WindowBounds, display: Option<String>) -> Saved {
        let (b, maximized) = match bounds {
            WindowBounds::Windowed(b) => (b, false),
            WindowBounds::Maximized(b) => (b, true),
            // Full screen comes back as the window it was before.
            WindowBounds::Fullscreen(b) => (b, false),
        };
        Saved { x: b.origin.x.as_f32(), y: b.origin.y.as_f32(), width: b.size.width.as_f32(), height: b.size.height.as_f32(), maximized, display }
    }

    fn to_json(&self) -> Value {
        json!({ "x": self.x, "y": self.y, "width": self.width, "height": self.height, "maximized": self.maximized, "display": self.display })
    }

    fn from_json(v: &Value) -> Option<Saved> {
        let num = |k: &str| v.get(k)?.as_f64().map(|n| n as f32).filter(|n| n.is_finite());
        Some(Saved {
            x: num("x")?,
            y: num("y")?,
            width: num("width")?,
            height: num("height")?,
            maximized: v.get("maximized").and_then(Value::as_bool).unwrap_or(false),
            display: v.get("display").and_then(Value::as_str).map(str::to_owned),
        })
    }

    /// The bounds to open with, and the display (by its index in `displays`) to open them on.
    /// `None` when they no longer make sense: their display is gone, or the size is absurd.
    fn restore(&self, min: Size<Pixels>, displays: &[(String, Bounds<Pixels>)], wayland: bool) -> Option<(WindowBounds, Option<usize>)> {
        let on = match &self.display {
            Some(uuid) => Some(displays.iter().position(|(d, _)| d == uuid)?),
            None => None,
        };
        let limit = on.map(|i| displays[i].1.size).unwrap_or(size(px(100_000.), px(100_000.)));
        if self.width < 1. || self.height < 1. || self.width > limit.width.as_f32() * 4. || self.height > limit.height.as_f32() * 4. {
            return None;
        }
        let b = Bounds::new(point(px(self.x), px(self.y)), size(px(self.width).max(min.width), px(self.height).max(min.height)));
        // Displays rearranged, or a hand-edited file: never open where nothing can show it. macOS
        // places a window relative to its display; elsewhere GPUI uses desktop coordinates.
        let relative = |d: &Bounds<Pixels>| Bounds::new(point(px(0.), px(0.)), d.size).intersects(&b);
        let shows = match on {
            // Wayland gives no global position (a window may come back at 0,0 on any output);
            // the size was checked above and the compositor places it.
            _ if wayland => true,
            Some(i) if cfg!(target_os = "macos") => relative(&displays[i].1),
            Some(i) => displays[i].1.intersects(&b),
            None => displays.is_empty() || displays.iter().any(|(_, d)| d.intersects(&b)),
        };
        if !shows {
            return None;
        }
        Some((if self.maximized { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) }, on))
    }
}

fn read(path: &Path) -> Option<Saved> {
    Saved::from_json(&serde_json::from_slice(&std::fs::read(path).ok()?).ok()?)
}

fn write(path: &Path, saved: &Saved) {
    if let Err(e) = std::fs::write(path, saved.to_json().to_string()) {
        log::warn!("could not remember the window's place: {e}");
    }
}

/// Where the main window was, to open it there again; `None` for the default.
pub(crate) fn restore(path: &Path, min: Size<Pixels>, cx: &App) -> Option<(WindowBounds, Option<DisplayId>)> {
    let saved = read(path)?;
    let displays: Vec<_> = cx.displays();
    let named: Vec<(String, Bounds<Pixels>)> = displays.iter().map(|d| (d.uuid().map(|u| u.to_string()).unwrap_or_default(), d.bounds())).collect();
    let (bounds, on) = saved.restore(min, &named, cx.compositor_name() == "Wayland")?;
    Some((bounds, on.map(|i| displays[i].id())))
}

/// Remembers where `window` is.
pub(crate) fn save(path: &Path, window: &Window, cx: &App) {
    let display = window.display(cx).and_then(|d| d.uuid().ok()).map(|u| u.to_string());
    write(path, &Saved::of(window.window_bounds(), display));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(display: Option<&str>, maximized: bool) -> Saved {
        Saved { x: 40., y: 50., width: 1000., height: 700., maximized, display: display.map(str::to_owned) }
    }

    fn min() -> Size<Pixels> {
        size(px(720.), px(480.))
    }

    fn screen(uuid: &str) -> (String, Bounds<Pixels>) {
        (uuid.into(), Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.))))
    }

    #[test]
    fn survives_a_round_trip_through_the_file() {
        let dir = std::env::temp_dir().join(format!("hearth-geometry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("window.json");
        write(&path, &saved(Some("A"), true));
        assert_eq!(read(&path), Some(saved(Some("A"), true)));
        std::fs::write(&path, "{\"x\": 1}").unwrap();
        assert_eq!(read(&path), None, "a damaged file is ignored");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn comes_back_on_its_display_and_maximized() {
        let displays = [screen("A"), screen("B")];
        let (bounds, on) = saved(Some("B"), true).restore(min(), &displays, false).unwrap();
        assert_eq!(on, Some(1));
        assert_eq!(bounds, WindowBounds::Maximized(Bounds::new(point(px(40.), px(50.)), size(px(1000.), px(700.)))));
        let (bounds, _) = saved(None, false).restore(min(), &displays, false).unwrap();
        assert!(matches!(bounds, WindowBounds::Windowed(_)));
    }

    #[test]
    fn a_vanished_display_or_odd_size_means_the_default_place() {
        assert_eq!(saved(Some("gone"), false).restore(min(), &[screen("A")], false), None);
        let mut tiny = saved(Some("A"), false);
        tiny.width = 0.;
        assert_eq!(tiny.restore(min(), &[screen("A")], false), None);
        let mut small = saved(Some("A"), false);
        small.width = 300.;
        let (bounds, _) = small.restore(min(), &[screen("A")], false).unwrap();
        assert_eq!(bounds.get_bounds().size.width, px(720.), "never below the minimum size");
        let mut lost = saved(Some("A"), false);
        lost.x = 1e9;
        assert_eq!(lost.restore(min(), &[screen("A")], false), None, "off every display");
        assert!(lost.restore(min(), &[screen("A")], true).is_some(), "Wayland reports no position to check");
    }

    #[test]
    fn full_screen_is_remembered_as_the_window_it_was() {
        let b = Bounds::new(point(px(1.), px(2.)), size(px(800.), px(600.)));
        let s = Saved::of(WindowBounds::Fullscreen(b), None);
        assert!(!s.maximized);
        assert_eq!((s.x, s.y, s.width, s.height), (1., 2., 800., 600.));
    }
}
