//! Keyboard shortcuts as data, for the help overlay and Settings, and the
//! actions the app-level handler dispatches. Keep in sync with the UI's key
//! bindings and the README.

/// Which modifier symbols to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Other,
}

impl Platform {
    pub fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Other
        }
    }

    /// The primary modifier: Command or Control.
    pub fn modifier(self) -> &'static str {
        match self {
            Platform::Mac => "\u{2318}",
            Platform::Other => "Ctrl",
        }
    }

    pub fn alt(self) -> &'static str {
        match self {
            Platform::Mac => "\u{2325}",
            Platform::Other => "Alt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    /// Alternative combos, each a list of keys pressed together.
    pub keys: Vec<Vec<String>>,
    pub label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutGroup {
    pub title: &'static str,
    pub items: Vec<Shortcut>,
}

pub fn shortcut_groups(p: Platform) -> Vec<ShortcutGroup> {
    let (m, a) = (p.modifier(), p.alt());
    let combo = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let sc = |keys: &[&[&str]], label| Shortcut { keys: keys.iter().map(|k| combo(k)).collect(), label };
    vec![
        ShortcutGroup {
            title: "Navigation",
            items: vec![
                sc(&[&[m, "K"]], "Jump to a buffer"),
                sc(&[&[a, "\u{2191}"], &[a, "\u{2193}"]], "Previous / next buffer"),
                sc(&[&[a, "\u{21e7}", "\u{2191}"], &[a, "\u{21e7}", "\u{2193}"]], "Previous / next unread"),
                sc(&[&[m, "1\u{2013}9"]], "Go to channel by position"),
                sc(&[&["Ctrl", "Tab"], &["Ctrl", "\u{21e7}", "Tab"]], "Recently used buffers"),
                match p {
                    Platform::Mac => sc(&[&[m, "["], &[m, "]"]], "Back / forward"),
                    Platform::Other => sc(&[&[a, "\u{2190}"], &[a, "\u{2192}"]], "Back / forward"),
                },
                // Cmd+W is the window menu's Close on macOS, so there only Cmd+Shift+W closes buffers.
                match p {
                    Platform::Mac => sc(&[&[m, "\u{21e7}", "W"]], "Close buffer"),
                    Platform::Other => sc(&[&[m, "W"], &[m, "\u{21e7}", "W"]], "Close buffer"),
                },
            ],
        },
        ShortcutGroup {
            title: "Panels",
            items: vec![
                sc(&[&[m, "F"]], "Filter messages"),
                sc(&[&[m, "\u{21e7}", "F"]], "Search all messages"),
                sc(&[&[m, "\u{21e7}", "A"]], "Recent mentions"),
                sc(&[&[m, "\u{21e7}", "M"]], "Toggle member list"),
                sc(&[&[m, "\u{21e7}", "D"]], "Toggle sidebar"),
                sc(&[&[m, ","]], "Settings"),
                sc(&[&[m, "/"]], "Keyboard shortcuts"),
                sc(&[&["Esc"]], "Close panel, cancel reply"),
            ],
        },
        ShortcutGroup {
            title: "Composer",
            items: vec![
                sc(&[&["Tab"], &["\u{21e7}", "Tab"]], "Complete nick, channel, command or alias"),
                sc(&[&[":", "name"]], "Suggest emoji (Tab or \u{21b5} picks, :name: inserts)"),
                sc(&[&["\u{2191}"], &["\u{2193}"]], "Input history"),
                sc(&[&["\u{21e7}", "\u{21b5}"]], "New line"),
                sc(&[&[m, "B"], &[m, "I"], &[m, "U"]], "Bold, italic, underline"),
                sc(&[&["PgUp"], &["PgDn"]], "Scroll messages"),
                sc(&[&["Home"], &["End"]], "Oldest / newest messages (empty box)"),
            ],
        },
    ]
}

/// What an app-level shortcut does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Switcher,
    PrevBuffer,
    NextBuffer,
    PrevUnread,
    NextUnread,
    /// Go to the n-th channel (from 1) of the current network.
    NthChannel(usize),
    CloseBuffer,
    /// Ctrl+Tab and Ctrl+Shift+Tab: the next or previous buffer by recent use.
    RecentNext,
    RecentPrev,
    Back,
    Forward,
    Filter,
    Search,
    Mentions,
    ToggleMembers,
    ToggleSidebar,
    Settings,
    Shortcuts,
    Escape,
}

/// The keys the app handler looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    /// Command on macOS, Control elsewhere.
    pub primary: bool,
    /// Control itself, which on macOS is not the primary key.
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// The action for a key press, if it is an app-level shortcut. `key` is the
/// lower-cased key name (`"k"`, `"arrowup"`, `"escape"`, `"1"`, `","`).
pub fn action_for(key: &str, m: Mods) -> Option<Action> {
    action_for_on(Platform::current(), key, m)
}

/// [`action_for`] on a given platform. Cmd+W is the window menu's Close on macOS, so only
/// Windows and Linux close the buffer with the primary key and W (as the help lists).
pub fn action_for_on(platform: Platform, key: &str, m: Mods) -> Option<Action> {
    if key == "tab" && (m.ctrl || (platform == Platform::Other && m.primary)) && !m.alt {
        return Some(if m.shift { Action::RecentPrev } else { Action::RecentNext });
    }
    if m.alt && !m.primary {
        return match (key, m.shift) {
            // On macOS Option+arrows move by word in the composer.
            ("arrowleft", false) if platform == Platform::Other => Some(Action::Back),
            ("arrowright", false) if platform == Platform::Other => Some(Action::Forward),
            ("arrowup", false) => Some(Action::PrevBuffer),
            ("arrowdown", false) => Some(Action::NextBuffer),
            ("arrowup", true) => Some(Action::PrevUnread),
            ("arrowdown", true) => Some(Action::NextUnread),
            _ => None,
        };
    }
    if key == "escape" && !m.primary && !m.alt {
        return Some(Action::Escape);
    }
    if !m.primary || m.alt {
        return None;
    }
    match (key, m.shift) {
        ("k", false) => Some(Action::Switcher),
        ("w", false) if platform == Platform::Other => Some(Action::CloseBuffer),
        ("w", true) => Some(Action::CloseBuffer),
        ("[", false) if platform == Platform::Mac => Some(Action::Back),
        ("]", false) if platform == Platform::Mac => Some(Action::Forward),
        ("d", true) => Some(Action::ToggleSidebar),
        ("f", false) => Some(Action::Filter),
        ("f", true) => Some(Action::Search),
        ("a", true) => Some(Action::Mentions),
        ("m", true) => Some(Action::ToggleMembers),
        (",", false) => Some(Action::Settings),
        ("/", false) => Some(Action::Shortcuts),
        (d, false) if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() && d != "0" => Some(Action::NthChannel(d.parse().ok()?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_follow_the_platform() {
        let mac = shortcut_groups(Platform::Mac);
        assert_eq!(mac[0].items[0].keys, vec![vec!["\u{2318}".to_string(), "K".to_string()]]);
        assert_eq!(shortcut_groups(Platform::Other)[0].items[1].keys[0][0], "Alt");
    }

    #[test]
    fn maps_keys_to_actions() {
        let p = Mods { primary: true, ..Mods::default() };
        assert_eq!(action_for("k", p), Some(Action::Switcher));
        assert_eq!(action_for("3", p), Some(Action::NthChannel(3)));
        assert_eq!(action_for("f", Mods { shift: true, ..p }), Some(Action::Search));
        assert_eq!(action_for("arrowdown", Mods { alt: true, shift: true, ..Mods::default() }), Some(Action::NextUnread));
        assert_eq!(action_for("a", Mods { shift: true, ..p }), Some(Action::Mentions));
        assert_eq!(action_for("a", p), None, "select all stays the field's");
        assert_eq!(action_for("k", Mods::default()), None);
        assert_eq!(action_for("escape", Mods::default()), Some(Action::Escape));
    }

    #[test]
    fn the_message_scrolling_keys_are_listed() {
        let labels: Vec<_> = shortcut_groups(Platform::Mac).into_iter().flat_map(|g| g.items).map(|i| i.label).collect();
        assert!(labels.contains(&"Scroll messages") && labels.contains(&"Oldest / newest messages (empty box)"));
    }

    #[test]
    fn the_primary_w_closes_a_buffer_only_off_macos() {
        let p = Mods { primary: true, ..Mods::default() };
        assert_eq!(action_for_on(Platform::Other, "w", p), Some(Action::CloseBuffer));
        assert_eq!(action_for_on(Platform::Mac, "w", p), None, "Cmd+W closes the window through the menu");
        assert_eq!(action_for_on(Platform::Mac, "w", Mods { shift: true, ..p }), Some(Action::CloseBuffer));
        // The help text agrees: Cmd+W is not listed on macOS.
        let keys = |pl| shortcut_groups(pl).into_iter().flat_map(|g| g.items).find(|i| i.label == "Close buffer").unwrap().keys;
        assert_eq!(keys(Platform::Mac).len(), 1);
        assert_eq!(keys(Platform::Other).len(), 2);
    }

    #[test]
    fn navigation_keys_avoid_the_composer_s_own() {
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let cmd = Mods { primary: true, ..Mods::default() };
        let alt = Mods { alt: true, ..Mods::default() };
        for pl in [Platform::Mac, Platform::Other] {
            assert_eq!(action_for_on(pl, "tab", ctrl), Some(Action::RecentNext));
            assert_eq!(action_for_on(pl, "tab", Mods { shift: true, ..ctrl }), Some(Action::RecentPrev));
            assert_eq!(action_for_on(pl, "tab", Mods::default()), None, "Tab completes in the composer");
            assert_eq!(action_for_on(pl, "d", Mods { shift: true, ..cmd }), Some(Action::ToggleSidebar));
        }
        assert_eq!(action_for_on(Platform::Mac, "[", cmd), Some(Action::Back));
        assert_eq!(action_for_on(Platform::Mac, "]", cmd), Some(Action::Forward));
        assert_eq!(action_for_on(Platform::Mac, "arrowleft", alt), None, "Option+Left moves by word on macOS");
        assert_eq!(action_for_on(Platform::Other, "arrowleft", alt), Some(Action::Back));
        assert_eq!(action_for_on(Platform::Other, "arrowright", alt), Some(Action::Forward));
    }
}
