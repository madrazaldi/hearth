//! The channel info drawer: topic and who set it, modes, member count, the ban
//! list and a link to the channel. It replaces the member list while open.

use crate::buffer::{BufId, BufferKind, ListEntry};
use crate::state::App;
use crate::time::format_short;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelDetails {
    pub id: BufId,
    pub name: String,
    pub topic: String,
    /// "Set by nick · Nov 5, 2026, 3:04 PM".
    pub topic_note: Option<String>,
    /// The mode letters ("+ntl"); arguments are in `mode_notes`, and a key is never shown.
    pub modes: String,
    pub mode_notes: Vec<String>,
    pub members: usize,
    /// The bans we know of (`/banlist` asks the server again).
    pub bans: Vec<BanRow>,
    pub can_moderate: bool,
    /// An `ircs://` link that joins the channel, when the network's address is known.
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BanRow {
    pub mask: String,
    /// "by nick · date", when the server said.
    pub note: String,
}

/// `#chan` as a URL path: `#` and anything outside the unreserved set is escaped.
fn url_target(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn channel_url(host: &str, port: u16, tls: bool, channel: &str) -> String {
    let scheme = if tls { "ircs" } else { "irc" };
    let default = if tls { 6697 } else { 6667 };
    let port = if port == default || port == 0 { String::new() } else { format!(":{port}") };
    format!("{scheme}://{host}{port}/{}", url_target(channel))
}

impl App {
    pub fn channel_details(&self, id: &BufId) -> Option<ChannelDetails> {
        let c = self.conns.get(&id.conn)?;
        let b = c.buf(&id.key).filter(|b| b.kind == BufferKind::Channel)?;
        let topic_note = (!b.topic_by.is_empty()).then(|| {
            let when = if b.topic_time > 0 { format!(" \u{b7} {}", format_short(b.topic_time, self.zone)) } else { String::new() };
            format!("Set by {}{when}", b.topic_by)
        });
        let modes = b.modes.split(' ').next().unwrap_or("").to_string();
        let mut mode_notes = Vec::new();
        if let Some(Some(limit)) = b.mode('l') {
            mode_notes.push(format!("At most {limit} members"));
        }
        if b.mode('k').is_some() {
            mode_notes.push("Needs a key to join".to_string());
        }
        if b.mode('i').is_some() {
            mode_notes.push("Invite only".to_string());
        }
        if b.mode('m').is_some() {
            mode_notes.push("Moderated: only voiced members speak".to_string());
        }
        let ban_row = |e: &ListEntry| {
            let mut note = Vec::new();
            if !e.set_by.is_empty() {
                note.push(format!("by {}", e.set_by.split('!').next().unwrap_or(&e.set_by)));
            }
            if e.set_at > 0 {
                note.push(format_short(e.set_at, self.zone));
            }
            BanRow { mask: e.mask.clone(), note: note.join(" \u{b7} ") }
        };
        // A bouncer network's own address, not the bouncer's.
        let net = c.parent_id.as_ref().zip(c.netid.as_ref()).and_then(|(p, n)| self.conns.get(p)?.networks.get(n));
        let address = match net {
            Some(a) => a
                .get("host")
                .filter(|h| !h.is_empty())
                .map(|h| (h.clone(), a.get("port").and_then(|p| p.parse().ok()).unwrap_or(0), a.get("tls").map(String::as_str) != Some("0"))),
            None => self.servers.iter().find(|s| s.id == c.server_id).filter(|s| !s.host.is_empty()).map(|s| (s.host.clone(), s.port, s.tls)),
        };
        let my_rank = b.member(&c.nick).and_then(|m| m.top_prefix()).and_then(|s| c.prefix().rank(s));
        Some(ChannelDetails {
            id: id.clone(),
            name: b.name.clone(),
            topic: b.topic.clone(),
            topic_note,
            modes,
            mode_notes,
            members: b.member_count(),
            bans: b.lists.get(&'b').map(|l| l.iter().map(ban_row).collect()).unwrap_or_default(),
            can_moderate: my_rank.is_some_and(|r| r <= c.prefix().rank('@').unwrap_or(0)),
            url: address.map(|(h, p, tls)| channel_url(&h, p, tls, &b.name)),
        })
    }

    /// Show or hide the channel info drawer (in place of the member list).
    pub fn toggle_channel_info(&mut self) {
        self.channel_info_open = !self.channel_info_open;
        self.env.touch();
    }
}
