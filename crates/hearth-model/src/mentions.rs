//! The mentions panel: the messages that highlighted us, across every buffer,
//! newest first. It reads what is loaded in memory (history fills buffers as
//! they are opened); a click opens the buffer at the message.

use crate::buffer::{BufId, BufferKind};
use crate::format::strip_formatting;
use crate::state::App;

/// How many mentions the panel lists.
pub const MENTIONS_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionRow {
    pub buf: BufId,
    /// "#hearth · Libera", or the person's nick for a query.
    pub place: String,
    pub nick: String,
    pub text: String,
    pub time: i64,
    /// "14:05", or the date for older ones.
    pub when: String,
    pub msgid: Option<String>,
    /// Newer than the buffer's read marker.
    pub unread: bool,
}

impl App {
    pub fn mentions(&self) -> Vec<MentionRow> {
        let mut rows: Vec<MentionRow> = Vec::new();
        for c in self.conns() {
            if c.is_control() {
                continue;
            }
            for b in c.all_buffers().filter(|b| b.kind != BufferKind::Server) {
                // Lines are in time order: the newest are enough.
                for l in b.lines().iter().rev().filter(|l| l.highlight && !l.is_self && !l.redacted).take(MENTIONS_LIMIT) {
                    rows.push(MentionRow {
                        buf: b.id(),
                        place: if b.kind == BufferKind::Channel { format!("{} · {}", b.name, c.name()) } else { b.name.clone() },
                        nick: l.nick.clone(),
                        text: strip_formatting(&l.text),
                        time: l.time,
                        when: String::new(),
                        msgid: l.msgid.clone(),
                        unread: l.time > b.read_marker,
                    });
                }
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.time));
        rows.truncate(MENTIONS_LIMIT);
        let today = self.zone.naive(self.now()).date();
        for r in &mut rows {
            let at = self.zone.naive(r.time);
            r.when = if at.date() == today { self.clock(r.time) } else { at.format("%b %-d").to_string() };
        }
        rows
    }

    pub fn toggle_mentions(&mut self) {
        self.mentions_open = !self.mentions_open;
        self.env.touch();
    }

    /// Close the panel and show the mention in its buffer.
    pub fn open_mention(&mut self, row: &MentionRow) {
        self.mentions_open = false;
        self.jump_to(&row.buf, row.time, row.msgid.as_deref());
    }
}
