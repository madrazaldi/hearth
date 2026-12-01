//! Desktop notifications. macOS goes through `mac`; Windows through GPUI's toasts, which
//! register the app's AppUserModelID so toasts carry Hearth's name and icon; Linux talks to
//! the freedesktop notification service over one D-Bus connection of its own.

use super::Commands;
use gpui_kit::{App, SystemNotification};
use std::collections::VecDeque;
use std::sync::OnceLock;

static COMMANDS: OnceLock<Commands> = OnceLock::new();

pub(super) fn init(commands: Commands, cx: &mut App) {
    #[cfg(windows)]
    {
        cx.set_app_identity(super::APP_ID, super::APP_NAME);
        let commands = commands.clone();
        cx.on_system_notification_response(move |response, _| {
            let command = parse_id(&response.tag).map_or(super::Command::Show, super::Command::Clicked);
            let _ = commands.try_send(command);
        });
    }
    #[cfg(not(windows))]
    let _ = cx;
    let _ = COMMANDS.set(commands);
}

/// The identifier a notification is posted under; its click comes back with it.
pub(super) fn id(tag: u64) -> String {
    format!("hearth-{tag}")
}

pub(super) fn parse_id(id: &str) -> Option<u64> {
    id.strip_prefix("hearth-")?.parse().ok()
}

#[cfg(target_os = "macos")]
pub(super) fn send(title: &str, body: &str, tag: u64, _cx: &App) {
    super::mac::notify(title, body, tag);
}

#[cfg(windows)]
pub(super) fn send(title: &str, body: &str, tag: u64, cx: &App) {
    cx.show_system_notification(toast(title, body, tag));
}

#[cfg(target_os = "linux")]
pub(super) fn send(title: &str, body: &str, tag: u64, _cx: &App) {
    xdg::send(title, body, tag);
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
pub(super) fn send(_title: &str, _body: &str, _tag: u64, _cx: &App) {}

#[cfg_attr(not(windows), allow(dead_code))]
fn toast(title: &str, body: &str, tag: u64) -> SystemNotification {
    SystemNotification { tag: id(tag).into(), title: title.to_string().into(), body: body.to_string().into(), actions: Vec::new() }
}

/// The notifications that may still be clicked, by the server's id, oldest first. Bounded,
/// since servers do not always report that a notification went away.
#[derive(Default)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Posted(VecDeque<(u32, u64)>);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Posted {
    const MAX: usize = 64;

    fn insert(&mut self, id: u32, tag: u64) {
        self.0.retain(|&(i, _)| i != id);
        if self.0.len() == Self::MAX {
            self.0.pop_front();
        }
        self.0.push_back((id, tag));
    }

    fn take(&mut self, id: u32) -> Option<u64> {
        let at = self.0.iter().position(|&(i, _)| i == id)?;
        self.0.remove(at).map(|(_, tag)| tag)
    }
}

#[cfg(target_os = "linux")]
mod xdg {
    //! One session-bus connection posts every notification and hears every click. Some
    //! servers (KDE's) send `ActionInvoked` only to the connection that posted, so posting
    //! and listening share it.

    use super::{COMMANDS, Posted};
    use std::collections::HashMap;
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex, OnceLock};
    use zbus::blocking::{Connection, MessageIterator};
    use zbus::zvariant::Value;

    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    struct Note {
        title: String,
        body: String,
        tag: u64,
    }

    pub(super) fn send(title: &str, body: &str, tag: u64) {
        static QUEUE: OnceLock<Option<Mutex<Sender<Note>>>> = OnceLock::new();
        let queue = QUEUE.get_or_init(|| {
            let (tx, rx) = channel::<Note>();
            // Posting waits on the bus, so it happens on a thread of its own.
            std::thread::Builder::new().name("hearth-notify".into()).spawn(move || run(rx)).ok()?;
            Some(Mutex::new(tx))
        });
        let note = Note { title: title.to_owned(), body: body.to_owned(), tag };
        if let Some(queue) = queue {
            let _ = queue.lock().map(|tx| tx.send(note));
        }
    }

    fn run(notes: std::sync::mpsc::Receiver<Note>) {
        let conn = match Connection::session() {
            Ok(conn) => conn,
            Err(e) => return log::warn!("no notifications: cannot reach the session bus: {e}"),
        };
        let posted = Arc::new(Mutex::new(Posted::default()));
        listen(&conn, posted.clone());
        for note in notes {
            match post(&conn, &note) {
                Ok(id) => {
                    if let Ok(mut posted) = posted.lock() {
                        posted.insert(id, note.tag);
                    }
                }
                Err(e) => log::warn!("could not post a notification: {e}"),
            }
        }
    }

    fn post(conn: &Connection, note: &Note) -> zbus::Result<u32> {
        // The icon and desktop entry are the names the .deb and AppImage install.
        let hints: HashMap<&str, Value<'_>> = HashMap::from([("desktop-entry", Value::from(super::super::DESKTOP_ID))]);
        let actions = ["default", "Open Hearth"];
        let reply = conn.call_method(
            Some(NAME),
            PATH,
            Some(NAME),
            "Notify",
            &(super::super::APP_NAME, 0u32, "hearth", note.title.as_str(), note.body.as_str(), &actions[..], hints, -1i32),
        )?;
        reply.body().deserialize::<u32>()
    }

    /// One thread hears the clicks (and closes) of every notification.
    fn listen(conn: &Connection, posted: Arc<Mutex<Posted>>) {
        let rule = match zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(NAME).and_then(|b| b.path(PATH)) {
            Ok(builder) => builder.build(),
            Err(e) => return log::warn!("notification clicks are off: {e}"),
        };
        let messages = match MessageIterator::for_match_rule(rule, conn, Some(64)) {
            Ok(messages) => messages,
            Err(e) => return log::warn!("notification clicks are off: {e}"),
        };
        let spawned = std::thread::Builder::new().name("hearth-notify-clicks".into()).spawn(move || {
            for message in messages.flatten() {
                let header = message.header();
                let clicked = match header.member().map(|m| m.as_str()) {
                    Some("ActionInvoked") => match message.body().deserialize::<(u32, String)>() {
                        Ok((id, action)) => posted.lock().ok().and_then(|mut p| p.take(id)).filter(|_| action == "default"),
                        Err(_) => None,
                    },
                    Some("NotificationClosed") => {
                        if let Ok((id, _)) = message.body().deserialize::<(u32, u32)>() {
                            // A click arrives before the close, so the tag is no longer needed.
                            let _ = posted.lock().map(|mut p| p.take(id));
                        }
                        None
                    }
                    _ => None,
                };
                if let (Some(tag), Some(commands)) = (clicked, COMMANDS.get()) {
                    let _ = commands.try_send(super::super::Command::Clicked(tag));
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("notification clicks are off: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_finds_its_tag_in_the_id() {
        assert_eq!(parse_id(&id(42)), Some(42));
        assert_eq!(parse_id("someone-else-42"), None);
        assert_eq!(parse_id("hearth-x"), None);
        assert_eq!(parse_id(&toast("t", "b", 7).tag), Some(7));
    }

    #[test]
    fn posted_notifications_are_bounded_and_taken_once() {
        let mut posted = Posted::default();
        for id in 0..(Posted::MAX as u32 + 1) {
            posted.insert(id, u64::from(id) + 100);
        }
        assert_eq!(posted.take(0), None, "the oldest made room");
        assert_eq!(posted.take(1), Some(101));
        assert_eq!(posted.take(1), None);
        posted.insert(5, 9);
        assert_eq!(posted.take(5), Some(9), "a reused id carries its newest tag");
    }
}
