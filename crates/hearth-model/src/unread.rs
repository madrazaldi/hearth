//! Unread and highlight counts, and the read marker (draft/read-marker).

use crate::env::Timer;
use crate::types::{Line, LineType};
use crate::Conn;

fn counted(t: LineType) -> bool {
    matches!(t, LineType::Privmsg | LineType::Action | LineType::Notice)
}

/// Messages from others after `read_marker`.
pub fn count_unread(lines: &[Line], read_marker: i64) -> usize {
    lines.iter().rev().take_while(|l| l.time > read_marker).filter(|l| !l.is_self && counted(l.kind)).count()
}

/// Highlights after `read_marker`; with `everything`, every message counts.
pub fn count_highlights(lines: &[Line], read_marker: i64, everything: bool) -> usize {
    lines.iter().rev().take_while(|l| l.time > read_marker).filter(|l| !l.is_self && (l.highlight || (everything && counted(l.kind)))).count()
}

/// Mark everything in the buffer read and, with draft/read-marker, tell the server (debounced).
pub(crate) fn mark_read(conn: &mut Conn, key: &str) {
    let has_marker = conn.has("draft/read-marker");
    let Some(b) = conn.buf_mut(key) else { return };
    b.hold_unread = false;
    let Some(last) = b.last_line().map(|l| l.time) else { return };
    if last <= b.read_marker {
        return;
    }
    b.set_read_marker(last);
    conn.save_markers_soon();
    if key.is_empty() || !has_marker {
        return;
    }
    // Debounced so scrolling through a burst sends one MARKREAD.
    conn.env.schedule(400, Timer::MarkRead { conn: conn.id.clone(), key: key.to_string() });
}

/// Move the read marker back to just before the newest message from someone else,
/// so the buffer counts as unread again. Local only: read markers on the server only move forward.
pub(crate) fn mark_unread(conn: &mut Conn, key: &str) {
    let Some(b) = conn.buf_mut(key) else { return };
    let Some(t) = b.lines().iter().rev().find(|l| !l.is_self && counted(l.kind)).map(|l| l.time) else { return };
    if b.read_marker >= t {
        b.set_read_marker(t - 1);
    }
    b.divider = b.read_marker;
    b.hold_unread = true;
}

/// Mark every buffer of a connection read.
pub(crate) fn mark_conn_read(conn: &mut Conn) {
    for key in std::iter::once(String::new()).chain(conn.keys()) {
        mark_read(conn, &key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(time: i64, kind: LineType, is_self: bool, highlight: bool) -> Line {
        let mut l = Line::new(time as u64, time, kind, "x", "t");
        l.is_self = is_self;
        l.highlight = highlight;
        l
    }

    #[test]
    fn counts_only_talk_from_others_after_the_marker() {
        let lines = vec![
            line(1, LineType::Privmsg, false, false),
            line(2, LineType::Join, false, false),
            line(3, LineType::Privmsg, true, false),
            line(4, LineType::Action, false, true),
            line(5, LineType::Notice, false, false),
        ];
        assert_eq!(count_unread(&lines, 0), 3);
        assert_eq!(count_unread(&lines, 4), 1);
        assert_eq!(count_highlights(&lines, 0, false), 1);
        assert_eq!(count_highlights(&lines, 0, true), 3);
    }
}

impl crate::App {
    /// Everything read, everywhere (the tray's Mark All Read). Walks every buffer, not just the sidebar's.
    pub fn mark_all_read(&mut self) {
        for conn in self.conns.values_mut() {
            let keys: Vec<String> = conn.all_buffers().map(|b| b.id().key).collect();
            for key in keys {
                mark_read(conn, &key);
            }
        }
        self.env.touch();
    }

    /// The window's title: the open buffer and its network, after the mentions waiting.
    pub fn window_title(&self) -> String {
        let place = self.active().and_then(|id| {
            let conn = self.conn(&id.conn)?;
            let b = self.buffer(id)?;
            Some(if id.is_server() { conn.name().to_string() } else { format!("{} · {}", b.name, conn.name()) })
        });
        let title = match place {
            Some(p) => format!("{p} \u{2014} Hearth"),
            None => "Hearth".to_string(),
        };
        match self.attention() {
            0 => title,
            n => format!("({n}) {title}"),
        }
    }
}

#[cfg(test)]
mod title_tests {
    use crate::testing::*;

    #[test]
    fn the_title_names_the_buffer_and_counts_mentions() {
        let mut app = new_app();
        assert_eq!(app.window_title(), "Hearth");
        connect(&mut app, &[], &[]);
        feed(&mut app, &[":me!u@h JOIN #a", ":me!u@h JOIN #b"]);
        app.open(&id_of(&app, "#a"));
        let net = app.conn(CONN).unwrap().name().to_string();
        assert_eq!(app.window_title(), format!("#a · {net} \u{2014} Hearth"));
        advance(&mut app, 1000);
        feed(&mut app, &[":ann!a@h PRIVMSG #b :me: look", ":ann!a@h PRIVMSG #b :me: here"]);
        assert_eq!(app.window_title(), format!("(2) #a · {net} \u{2014} Hearth"));
        app.open(&crate::BufId::server(CONN));
        assert_eq!(app.window_title(), format!("(2) {net} \u{2014} Hearth"));
    }

    #[test]
    fn mark_all_read_clears_every_buffer() {
        let mut app = new_app();
        connect(&mut app, &[], &[]);
        feed(&mut app, &[":me!u@h JOIN #a", ":me!u@h JOIN #b"]);
        advance(&mut app, 1000);
        feed(&mut app, &[":ann!a@h PRIVMSG #a :hi", ":ann!a@h PRIVMSG #b :me: look", ":ann!a@h PRIVMSG me :psst"]);
        assert!(app.attention() > 0);
        app.mark_all_read();
        assert_eq!(app.attention(), 0);
        assert_eq!(buf(&app, "#a").unread(), 0);
        assert_eq!(buf(&app, "#b").unread(), 0);
        assert_eq!(buf(&app, "ann").unread(), 0);
    }
}
