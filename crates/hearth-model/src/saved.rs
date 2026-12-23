//! Saved buffers: which channels and queries to reopen after a restart.

use crate::buffer::{Buffer, BufferKind};
use crate::effect::{Effect, Reply};
use crate::state::{App, Pending};
use crate::types::{ConnStatus, SavedBuffer, ServerConfig};
use crate::{history, Conn};

/// What we PING a bouncer with once connected: its PONG comes after the JOINs it opens with.
pub(crate) const JOINED_TOKEN: &str = "hearth-joined";

/// The answer to `LoadSessions`: show the servers we are connecting to as they
/// were last time. The rest wait until they are connected to.
pub(crate) fn sessions_loaded(app: &mut App, result: Result<Reply, String>) {
    let Ok(Reply::Sessions(list)) = result else { return };
    let auto: Vec<String> = app.servers.iter().filter(|s| s.autoconnect).map(|s| s.id.clone()).collect();
    let mut now = Vec::new();
    for s in list {
        if auto.contains(&s.server) {
            now.push(s.network.clone());
        }
        app.sessions.insert(s.network.clone(), s);
    }
    for id in &now {
        restore_session(app, id);
    }
    if !now.is_empty() && app.active.is_none() {
        // The buffer that was open is gone.
        app.restore_key = None;
        let first = app.all_buffer_ids().into_iter().find(|id| !id.is_server());
        if let Some(id) = first {
            app.open(&id);
        }
    }
}

/// Fill in a connection from last time, unless it is already up.
pub(crate) fn restore_session(app: &mut App, id: &str) {
    let Some(s) = app.sessions.remove(id) else { return };
    let parent = s.netid.is_some().then(|| s.server.clone());
    app.add_conn(id, &s.server, parent, s.netid);
    app.with_conn(id, |app, conn| {
        if conn.status == ConnStatus::Connected || conn.buffers_loaded {
            return;
        }
        conn.nick = s.info.nick;
        conn.caps = s.info.caps.into_iter().collect();
        conn.saved_name = s.name;
        app.set_isupport(conn, s.info.isupport);
        let mut keys = Vec::new();
        for saved in s.buffers {
            let kind = if saved.kind == "channel" { BufferKind::Channel } else { BufferKind::Query };
            let key = conn.ensure(&saved.name, Some(kind));
            let b = conn.buf_mut(&key).unwrap();
            if kind == BufferKind::Channel {
                b.want_joined = true;
                b.rejoining = true;
                // A key from an irc:// link opened just now is newer than the saved one.
                if b.join_key.is_empty() {
                    b.join_key = saved.key;
                }
            }
            if saved.read > 0 {
                b.set_read_marker(saved.read);
            }
            keys.push(key);
        }
        conn.buffers_loaded = true;
        for key in &keys {
            app.maybe_restore_active(conn, key);
        }
        app.maybe_restore_active(conn, "");
        // The open one is being read already.
        for key in &keys {
            history::read_log(app, conn, key);
        }
    });
}

/// The bouncer has sent its JOINs: channels it no longer has us in go. If it
/// has us in none, the network itself is down, and they stay as they were.
pub(crate) fn joins_done(app: &mut App, conn: &mut Conn) {
    let up = conn.buffers_iter().any(|b| b.joined);
    for key in conn.keys() {
        let id = conn.buf_id(&key);
        let Some(b) = conn.buf_mut(&key).filter(|b| b.rejoining) else { continue };
        b.rejoining = false;
        b.touch();
        if !up {
            continue;
        }
        b.want_joined = false;
        if app.active.as_ref() != Some(&id) {
            conn.remove_buffer(&key);
            app.timeline_cache.borrow_mut().remove(&id);
        }
    }
    if up {
        conn.save_buffers_soon();
    }
}

/// Queries, plus channels we mean to be in.
pub fn saved_list(conn: &Conn) -> Vec<SavedBuffer> {
    conn.buffers_iter()
        .filter(|b| b.kind == BufferKind::Query || (b.kind == BufferKind::Channel && b.want_joined))
        .map(|b| SavedBuffer {
            name: b.name.clone(),
            kind: if b.kind == BufferKind::Query { "query".into() } else { "channel".into() },
            key: b.join_key.clone(),
            read: b.read_marker,
        })
        .collect()
}

/// JOIN commands for `chans`, ten per line.
pub fn rejoin_commands(chans: &[(&str, &str)]) -> Vec<String> {
    chans
        .chunks(10)
        .map(|group| {
            // Keyed channels must come first so keys line up by position.
            let keyed: Vec<_> = group.iter().filter(|(_, k)| !k.is_empty()).collect();
            let names = keyed.iter().map(|(n, _)| *n).chain(group.iter().filter(|(_, k)| k.is_empty()).map(|(n, _)| *n)).collect::<Vec<_>>().join(",");
            if keyed.is_empty() {
                format!("JOIN {names}")
            } else {
                format!("JOIN {names} {}", keyed.iter().map(|(_, k)| *k).collect::<Vec<_>>().join(","))
            }
        })
        .collect()
}

/// The JOIN lines for channels we meant to be in that the server config won't join itself.
pub(crate) fn rejoin_lines(conn: &Conn, cfg: Option<&ServerConfig>) -> Vec<String> {
    let auto: Vec<String> = cfg.map(|c| c.autojoin.iter().map(|a| conn.fold(a.trim())).collect()).unwrap_or_default();
    let chans: Vec<&Buffer> = conn.buffers_iter().filter(|b| b.kind == BufferKind::Channel && b.want_joined && !auto.contains(&b.key())).collect();
    let pairs: Vec<(&str, &str)> = chans.iter().map(|b| (b.name.as_str(), b.join_key.as_str())).collect();
    rejoin_commands(&pairs)
}

pub(crate) fn restore_buffers(app: &mut App, conn: &mut Conn) {
    let req = app.env.next_req();
    app.pending.insert(req, Pending::Restore { conn: conn.id.clone() });
    app.env.emit(Effect::LoadBuffers { req, conn: conn.id.clone() });
}

/// The answer to `LoadBuffers`: reopen what was saved, then finish connecting.
pub(crate) fn restore_done(app: &mut App, conn_id: &str, result: Result<Reply, String>) {
    app.with_conn(conn_id, |app, conn| {
        let mut known = None;
        if let Ok(Reply::Buffers(saved)) = result {
            known = Some(saved.iter().map(|s| conn.fold(&s.name)).collect::<Vec<_>>());
            for s in saved {
                // Bouncers keep their own channel list; only restore conversations there.
                if s.kind == "channel" && conn.netid.is_some() {
                    continue;
                }
                let kind = if s.kind == "channel" { BufferKind::Channel } else { BufferKind::Query };
                let key = conn.ensure(&s.name, Some(kind));
                if kind == BufferKind::Channel {
                    let b = conn.buf_mut(&key).unwrap();
                    b.want_joined = true;
                    // A key from an irc:// link opened just now is newer than the saved one.
                    if b.join_key.is_empty() {
                        b.join_key = s.key;
                    }
                } else {
                    // What was missed is asked for once the server has said which conversations went on.
                    history::read_log(app, conn, &key);
                }
                app.maybe_restore_active(conn, &key);
            }
        }
        conn.buffers_loaded = true;
        // Nothing is saved until the list is loaded, and the server may have been quicker than the disk.
        if known.is_some_and(|known| saved_list(conn).iter().any(|b| !known.contains(&conn.fold(&b.name)))) {
            conn.save_buffers_soon();
        }
        app.finish_connected(conn);
    });
}

// ── Pins, drafts ──────────────────────────────────────────────

/// Put the draft saved for this buffer in its composer, the first time it is opened.
pub(crate) fn restore_draft(app: &App, conn: &mut Conn, key: &str) {
    let Some(b) = conn.buf_mut(key) else { return };
    if std::mem::replace(&mut b.draft_restored, true) || !b.composer.text.is_empty() {
        return;
    }
    if let Some(text) = app.settings.drafts.get(&b.pref_key()) {
        b.composer.text = text.clone();
        b.composer.caret = text.len();
        b.touch_draft();
    }
}

impl App {
    /// A conn's channels and queries in sidebar order: pinned ones first.
    pub fn ordered_buffers<'a>(&self, c: &'a Conn) -> Vec<&'a Buffer> {
        let mut list = c.channel_buffers();
        // Stable, so pinned and unpinned keep their own order.
        list.sort_by_key(|b| !self.is_pinned(b));
        list
    }

    pub fn is_pinned(&self, b: &Buffer) -> bool {
        !self.settings.pinned.is_empty() && self.settings.pinned.contains(&b.pref_key())
    }

    pub fn set_pinned(&mut self, id: &crate::BufId, pinned: bool) {
        let Some(b) = self.buffer(id) else { return };
        if b.kind == BufferKind::Server || self.is_pinned(b) == pinned {
            return;
        }
        let pref = b.pref_key();
        self.update_settings(|s| {
            s.pinned.retain(|p| *p != pref);
            if pinned {
                s.pinned.push(pref);
            }
        });
    }

    /// Unsent text in the buffer's composer, or saved from last time and not yet opened.
    pub fn has_draft(&self, b: &Buffer) -> bool {
        !b.composer.text.trim().is_empty() || (!b.draft_restored && self.settings.drafts.contains_key(&b.pref_key()))
    }

    /// Quitting: write now what the draft and settings timers were still waiting to save.
    pub fn flush_saves(&mut self) {
        self.save_drafts();
        self.env.cancel(&crate::env::Timer::SaveDrafts);
        self.env.cancel(&crate::env::Timer::SaveSettings);
        self.env.emit(crate::effect::Effect::SaveSettings { settings: self.settings.clone() });
        for c in self.conns.values() {
            let timer = crate::env::Timer::SaveBuffers { conn: c.id.clone() };
            if self.env.is_scheduled(&timer) {
                self.env.cancel(&timer);
                self.env.emit(crate::effect::Effect::SaveBuffers { conn: c.id.clone(), buffers: saved_list(c) });
            }
        }
    }

    /// Write the composers' text into the settings, for the next launch.
    pub(crate) fn save_drafts(&mut self) {
        let mut drafts = self.settings.drafts.clone();
        // Also any saved before drafts were checked for passwords.
        drafts.retain(|_, t| !crate::state::secret_input(t));
        for c in self.conns.values() {
            for b in c.all_buffers() {
                // A buffer not opened yet holds its saved draft only in the settings.
                if !b.draft_restored && b.composer.text.is_empty() {
                    continue;
                }
                // A half-typed /msg NickServ IDENTIFY must not land in the config file.
                // In a NickServ query, the text itself is the services command.
                let secret = crate::state::secret_input(&b.composer.text) || (b.kind == BufferKind::Query && crate::state::is_services(&b.name.to_lowercase()));
                if b.composer.text.trim().is_empty() || secret {
                    drafts.remove(&b.pref_key());
                } else {
                    drafts.insert(b.pref_key(), b.composer.text.clone());
                }
            }
        }
        if drafts != self.settings.drafts {
            self.update_settings(|s| s.drafts = drafts);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejoins_ten_per_line_with_keyed_channels_first() {
        let cmds = rejoin_commands(&[("#a", ""), ("#b", "k1"), ("#c", "k2")]);
        assert_eq!(cmds, vec!["JOIN #b,#c,#a k1,k2"]);
        let many: Vec<(&str, &str)> = (0..12).map(|_| ("#x", "")).collect();
        assert_eq!(rejoin_commands(&many).len(), 2);
        assert!(rejoin_commands(&[]).is_empty());
    }
}
