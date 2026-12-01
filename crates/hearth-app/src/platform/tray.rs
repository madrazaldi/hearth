//! The system tray icon: Show Hearth / Mark All Read / Quit Hearth, the unread
//! count as its tooltip and a dot on the icon while mentions wait.

use super::{APP_NAME, Command, Commands};
use std::cell::Cell;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// A monochrome template image that macOS tints for the menu bar.
#[cfg(target_os = "macos")]
const ICON: &[u8] = include_bytes!("../../assets/tray/tray-template@2x.png");
#[cfg(not(target_os = "macos"))]
const ICON: &[u8] = include_bytes!("../../assets/tray/tray-icon.png");

const SHOW: &str = "show";
const MARK_ALL_READ: &str = "mark-all-read";
const QUIT: &str = "quit";

/// The dot's colour where the icon is not a template (macOS tints templates itself).
const DOT: [u8; 4] = [0xE5, 0x48, 0x4D, 0xFF];

pub struct Tray {
    icon: TrayIcon,
    plain: (Vec<u8>, u32, u32),
    dotted: Cell<bool>,
}

/// Must run on the main thread, inside GPUI's run loop (macOS and Windows put
/// the icon on the thread that creates it). `None` when the platform has no
/// tray, e.g. a Linux session without a StatusNotifier host.
pub fn create(commands: Commands) -> Option<Tray> {
    let menu = Menu::new();
    let show = MenuItem::with_id(SHOW, format!("Show {APP_NAME}"), true, None);
    let mark = MenuItem::with_id(MARK_ALL_READ, "Mark All Read", true, None);
    let quit = MenuItem::with_id(QUIT, format!("Quit {APP_NAME}"), true, None);
    menu.append_items(&[&show, &mark, &PredefinedMenuItem::separator(), &quit]).ok()?;

    // The handlers run on the platform's UI thread (or the tray's own thread
    // on Linux); the channel carries them over to GPUI.
    let menu_commands = commands.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let command = match event.id.0.as_str() {
            SHOW => Command::Show,
            MARK_ALL_READ => Command::MarkAllRead,
            QUIT => Command::Quit,
            _ => return,
        };
        let _ = menu_commands.try_send(command);
    }));
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if shows_window(&event) {
            let _ = commands.try_send(Command::Show);
        }
    }));

    let plain = rgba()?;
    let builder = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip(APP_NAME);
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(to_icon(&plain)?);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(to_icon(&plain)?);
    match builder.build() {
        Ok(icon) => Some(Tray { icon, plain, dotted: Cell::new(false) }),
        Err(e) => {
            log::warn!("no tray icon: {e}");
            None
        }
    }
}

/// Which clicks on the icon bring the window back. Windows: a left double click (a
/// right click opens the menu). Linux: the StatusNotifier "activate", which tray-icon
/// reports as a left button release. macOS opens the menu on any click, so none.
fn shows_window(event: &TrayIconEvent) -> bool {
    if cfg!(windows) {
        matches!(event, TrayIconEvent::DoubleClick { button: MouseButton::Left, .. })
    } else if cfg!(target_os = "linux") {
        matches!(event, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. })
    } else {
        false
    }
}

impl Tray {
    /// There is no per-tray badge on Windows or Linux, so the count rides on the
    /// tooltip, and a dot on the icon says that something is waiting.
    pub fn set_badge(&self, count: u32) {
        let tooltip = match count {
            0 => APP_NAME.to_string(),
            1 => format!("{APP_NAME}: 1 unread mention"),
            n => format!("{APP_NAME}: {n} unread mentions"),
        };
        let _ = self.icon.set_tooltip(Some(tooltip));

        let dotted = count > 0;
        if self.dotted.replace(dotted) == dotted {
            return;
        }
        let (mut pixels, width, height) = self.plain.clone();
        if dotted {
            add_dot(&mut pixels, width, height, if cfg!(target_os = "macos") { [0, 0, 0, 0xFF] } else { DOT });
        }
        let Some(icon) = to_icon(&(pixels, width, height)) else { return };
        #[cfg(target_os = "macos")]
        let _ = self.icon.set_icon_templated(Some(icon));
        #[cfg(not(target_os = "macos"))]
        let _ = self.icon.set_icon(Some(icon));
    }
}

fn rgba() -> Option<(Vec<u8>, u32, u32)> {
    let rgba = image::load_from_memory(ICON).ok()?.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some((rgba.into_raw(), width, height))
}

fn to_icon((pixels, width, height): &(Vec<u8>, u32, u32)) -> Option<Icon> {
    Icon::from_rgba(pixels.clone(), *width, *height).ok()
}

/// Paints a filled circle, a third of the icon across, into its top-right corner.
fn add_dot(pixels: &mut [u8], width: u32, height: u32, color: [u8; 4]) {
    let d = width.min(height) as f32 / 3.0;
    let (cx, cy, r) = (width as f32 - d / 2.0, d / 2.0, d / 2.0);
    for y in 0..height {
        for x in 0..width {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            if dx * dx + dy * dy <= r * r {
                let i = ((y * width + x) * 4) as usize;
                pixels[i..i + 4].copy_from_slice(&color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dot_sits_in_the_top_right_corner() {
        let (w, h) = (12, 12);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        add_dot(&mut pixels, w, h, DOT);
        let at = |x: u32, y: u32| &pixels[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(10, 1), DOT);
        assert_eq!(at(1, 10), [0, 0, 0, 0]);
        assert_eq!(at(1, 1), [0, 0, 0, 0]);
    }

    #[test]
    fn clicks_that_show_the_window_depend_on_the_platform() {
        let click = |button, button_state| TrayIconEvent::Click {
            id: Default::default(),
            position: Default::default(),
            rect: Default::default(),
            button,
            button_state,
        };
        let double = TrayIconEvent::DoubleClick { id: Default::default(), position: Default::default(), rect: Default::default(), button: MouseButton::Left };
        assert_eq!(shows_window(&click(MouseButton::Left, MouseButtonState::Up)), cfg!(target_os = "linux"));
        assert!(!shows_window(&click(MouseButton::Left, MouseButtonState::Down)));
        assert!(!shows_window(&click(MouseButton::Right, MouseButtonState::Up)));
        assert_eq!(shows_window(&double), cfg!(windows));
    }
}
