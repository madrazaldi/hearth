//! Local SQLite storage: a message log with full-text search, the buffers each
//! connection had open, and STS policies.
//!
//! Writes go through a dedicated thread that batches them into transactions,
//! so logging never blocks a connection actor. Reads use their own connection
//! (WAL mode lets them run alongside the writer), which cannot write: every
//! change goes through the writer thread, in the order it was asked for.

use crate::irc::message::Message;
use crate::irc::time::{format_ms, now_ms, parse_ms};
use anyhow::Result;
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

/// Dropped while the log is cleared (see `Db::clear_logs`) and put back after.
const DELETE_TRIGGER: &str = "
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;";

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY,
    network TEXT NOT NULL,
    target TEXT NOT NULL,
    time INTEGER NOT NULL,
    msgid TEXT,
    nick TEXT NOT NULL,
    command TEXT NOT NULL,
    text TEXT NOT NULL,
    raw TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_by_target ON messages (network, target, time);
CREATE UNIQUE INDEX IF NOT EXISTS messages_by_msgid ON messages (network, msgid) WHERE msgid IS NOT NULL;
CREATE INDEX IF NOT EXISTS messages_by_time ON messages (time);
CREATE INDEX IF NOT EXISTS messages_by_nick ON messages (nick COLLATE NOCASE, time);
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5 (
    text, content = 'messages', content_rowid = 'id', tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text);
END;
CREATE TABLE IF NOT EXISTS buffers (
    network TEXT NOT NULL,
    folded TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL DEFAULT '',
    read INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (network, folded)
);
CREATE TABLE IF NOT EXISTS sessions (
    network TEXT PRIMARY KEY,
    server TEXT NOT NULL,
    netid TEXT,
    name TEXT NOT NULL DEFAULT '',
    info TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS sts (
    host TEXT PRIMARY KEY,
    port INTEGER NOT NULL,
    expires INTEGER NOT NULL
);
";

/// The log holds private conversations: readable by its owner only.
fn private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let made = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path);
        if let Err(e) = made.and_then(|f| f.set_permissions(std::fs::Permissions::from_mode(0o600))) {
            log::warn!("could not restrict {}: {e}", path.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

const HISTORY_BEFORE: &str = "SELECT raw FROM messages WHERE network = ?1 AND target = ?2 AND time < ?3 ORDER BY time DESC, id DESC LIMIT ?4";
const HISTORY_AFTER: &str = "SELECT raw FROM messages WHERE network = ?1 AND target = ?2 AND time > ?3 ORDER BY time ASC, id ASC LIMIT ?4";
const PAGE: &str = "SELECT time, id, raw FROM messages WHERE network = ?1 AND target = ?2 AND (time, id) > (?3, ?4) ORDER BY time ASC, id ASC LIMIT ?5";

fn migrate(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(&format!("{SCHEMA}{DELETE_TRIGGER}"))?;
    // Databases from 0.2 and earlier have no read markers.
    if db.prepare("SELECT read FROM buffers LIMIT 0").is_err() {
        db.execute_batch("ALTER TABLE buffers ADD COLUMN read INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
}

/// One message to append to the log.
pub struct LogEntry {
    pub network: String,
    /// Case-folded buffer name.
    pub target: String,
    pub msg: Message,
}

enum Write {
    Log(LogEntry),
    /// A page of history from the server, which may hold lines already logged.
    Page {
        network: String,
        target: String,
        msgs: Vec<Message>,
    },
    Redact {
        network: String,
        msgid: String,
    },
    Rename {
        network: String,
        from: String,
        to: String,
    },
    /// A change that is not a log line, run on its own between batches. Its result goes back to the caller.
    Job(Job, mpsc::Sender<rusqlite::Result<usize>>),
    Flush(mpsc::Sender<()>),
    /// Apply what precedes it, then end the writer and close its connection.
    Close(mpsc::Sender<()>),
}

type Job = Box<dyn FnOnce(&mut Connection) -> rusqlite::Result<usize> + Send>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedBuffer {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub key: String,
    /// The read marker (ms), or 0 if there was none.
    #[serde(default)]
    pub read: i64,
}

/// What was known about a connection when it was last up, enough to show it
/// and its buffers before the network answers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionInfo {
    pub nick: String,
    pub caps: Vec<String>,
    pub isupport: BTreeMap<String, String>,
}

/// A connection as it was when last up, with the buffers it had open.
#[derive(Debug, Clone)]
pub struct SavedSession {
    pub network: String,
    pub server: String,
    /// The bouncer network it was bound to.
    pub netid: Option<String>,
    /// The bouncer's name for that network.
    pub name: String,
    pub info: SessionInfo,
    pub buffers: Vec<SavedBuffer>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub network: String,
    pub target: String,
    pub msg: Message,
}

/// A log search. Every field but `limit` narrows it; without `text` it lists
/// the messages the other filters match.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchQuery {
    pub text: String,
    pub network: Option<String>,
    /// Case-folded buffer name.
    pub target: Option<String>,
    /// Sender nick, compared case-insensitively.
    pub from: Option<String>,
    /// Bounds in ms, exclusive.
    pub before: Option<i64>,
    pub after: Option<i64>,
    pub limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StsPolicy {
    pub port: u16,
    pub expires: i64,
}

pub struct Db {
    read: Mutex<Connection>,
    writes: mpsc::Sender<Write>,
    enabled: AtomicBool,
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        private(path);
        let writer = Connection::open(path)?;
        migrate(&writer)?;
        let read = Connection::open(path)?;
        read.pragma_update(None, "query_only", true)?;
        // The journal files take the database's mode when SQLite creates them; ones from an older build keep theirs.
        for suffix in ["-wal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            if Path::new(&side).exists() {
                private(Path::new(&side));
            }
        }
        Ok(Self::with(writer, read))
    }

    /// A private in-memory database, for tests.
    pub fn memory() -> Result<Db> {
        // Two handles on one named shared-cache database.
        let uri = format!("file:hearth-{}?mode=memory&cache=shared", uuid::Uuid::new_v4().simple());
        let flags = rusqlite::OpenFlags::default() | rusqlite::OpenFlags::SQLITE_OPEN_URI;
        let writer = Connection::open_with_flags(&uri, flags)?;
        migrate(&writer)?;
        let read = Connection::open_with_flags(&uri, flags)?;
        read.pragma_update(None, "query_only", true)?;
        // Without WAL's snapshots a read would lock the table and fail the writer.
        read.pragma_update(None, "read_uncommitted", true)?;
        Ok(Self::with(writer, read))
    }

    fn with(writer: Connection, read: Connection) -> Db {
        let (tx, rx) = mpsc::channel::<Write>();
        std::thread::Builder::new().name("hearth-db".into()).spawn(move || write_loop(writer, rx)).expect("spawn db thread");
        Db { read: Mutex::new(read), writes: tx, enabled: AtomicBool::new(true) }
    }

    pub fn set_logging(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    pub fn logging(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn log(&self, entry: LogEntry) {
        if self.logging() {
            let _ = self.writes.send(Write::Log(entry));
        }
    }

    /// Append a page of history the server sent for one buffer, leaving out
    /// what is already there.
    pub fn log_page(&self, network: &str, target: &str, msgs: Vec<Message>) {
        if self.logging() && !msgs.is_empty() {
            let _ = self.writes.send(Write::Page { network: network.into(), target: target.into(), msgs });
        }
    }

    pub fn redact(&self, network: &str, msgid: &str) {
        let _ = self.writes.send(Write::Redact { network: network.into(), msgid: msgid.into() });
    }

    /// Move a buffer's log to a new (case-folded) name, e.g. after a channel
    /// rename. Queued behind pending writes so none land under the old name.
    pub fn rename_target(&self, network: &str, from: &str, to: &str) {
        if from != to {
            let _ = self.writes.send(Write::Rename { network: network.into(), from: from.into(), to: to.into() });
        }
    }

    /// Block until every queued write is committed. Reads call it first, so
    /// they never miss a message that has already been received.
    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.writes.send(Write::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    /// Run a change on the writer thread, behind everything already queued,
    /// and wait for its result (the number of rows it reports).
    fn write(&self, job: impl FnOnce(&mut Connection) -> rusqlite::Result<usize> + Send + 'static) -> Result<usize> {
        let (tx, rx) = mpsc::channel();
        let closed = || anyhow::anyhow!("the message log is closed");
        self.writes.send(Write::Job(Box::new(job), tx)).map_err(|_| closed())?;
        Ok(rx.recv().map_err(|_| closed())??)
    }

    /// Like [`Db::write`] without waiting, for changes nothing depends on yet.
    fn queue(&self, job: impl FnOnce(&mut Connection) -> rusqlite::Result<usize> + Send + 'static) {
        let job = move |db: &mut Connection| job(db).inspect_err(|e| log::warn!("updating the database failed: {e}"));
        let _ = self.writes.send(Write::Job(Box::new(job), mpsc::channel().0));
    }

    /// Flush, then close the files. Windows cannot delete a database that is
    /// still open. Later writes are dropped and reads fail.
    pub fn close(&self) {
        let (tx, rx) = mpsc::channel();
        if self.writes.send(Write::Close(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        if let Ok(blank) = Connection::open_in_memory() {
            *self.read.lock().unwrap() = blank;
        }
    }

    /// Up to `limit` messages in `target` before `before` (ms), oldest first.
    pub fn history(&self, network: &str, target: &str, before: Option<i64>, limit: usize) -> Result<Vec<Message>> {
        self.flush();
        let db = self.read.lock().unwrap();
        let mut stmt = db.prepare_cached(HISTORY_BEFORE)?;
        let rows = stmt.query_map(params![network, target, before.unwrap_or(i64::MAX), limit as i64], |r| r.get::<_, String>(0))?;
        let mut out: Vec<Message> = rows.filter_map(|r| r.ok()).filter_map(|raw| serde_json::from_str(&raw).ok()).collect();
        out.reverse();
        Ok(out)
    }

    /// Messages after `after` (ms), oldest first.
    pub fn history_after(&self, network: &str, target: &str, after: i64, limit: usize) -> Result<Vec<Message>> {
        self.flush();
        let db = self.read.lock().unwrap();
        let mut stmt = db.prepare_cached(HISTORY_AFTER)?;
        let rows = stmt.query_map(params![network, target, after, limit as i64], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(|r| r.ok()).filter_map(|raw| serde_json::from_str(&raw).ok()).collect())
    }

    /// A page of a buffer's log, oldest first, as (time, row id, message):
    /// the `limit` messages after the position `after`, or the first ones.
    /// Paging by position reaches every row, however many share a time.
    pub fn page(&self, network: &str, target: &str, after: Option<(i64, i64)>, limit: usize) -> Result<Vec<(i64, i64, Message)>> {
        self.flush();
        let db = self.read.lock().unwrap();
        let mut stmt = db.prepare_cached(PAGE)?;
        let (time, id) = after.unwrap_or((i64::MIN, i64::MIN));
        let rows =
            stmt.query_map(params![network, target, time, id, limit as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
        Ok(rows.filter_map(|r| r.ok()).filter_map(|(time, id, raw)| Some((time, id, serde_json::from_str(&raw).ok()?))).collect())
    }

    /// When (ms) the newest logged message on `network` was sent, leaving
    /// out any dated after `latest`.
    pub fn last_time(&self, network: &str, latest: i64) -> Option<i64> {
        self.flush();
        let db = self.read.lock().unwrap();
        db.query_row("SELECT MAX(time) FROM messages WHERE network = ?1 AND time <= ?2", params![network, latest], |r| r.get::<_, Option<i64>>(0))
            .ok()
            .flatten()
    }

    /// Search the log, newest first.
    pub fn search(&self, q: &SearchQuery) -> Result<Vec<SearchHit>> {
        self.flush();
        let fts = fts_query(&q.text);
        if fts.is_none() && (!q.text.trim().is_empty() || (q.from.is_none() && q.target.is_none() && q.before.is_none() && q.after.is_none())) {
            return Ok(Vec::new());
        }
        let (sql, args) = search_sql(q, fts);
        let db = self.read.lock().unwrap();
        let mut stmt = db.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        Ok(rows
            .filter_map(|r| r.ok())
            .filter_map(|(network, target, raw)| Some(SearchHit { network, target, msg: serde_json::from_str(&raw).ok()? }))
            .collect())
    }

    /// Forget everything logged for a server (and its bouncer networks).
    pub fn forget_server(&self, server: &str) -> Result<()> {
        let server = server.to_string();
        self.write(move |db| {
            let (lo, hi) = child_networks(&server);
            let tx = db.transaction()?;
            tx.execute("DELETE FROM messages WHERE network = ?1 OR (network >= ?2 AND network < ?3)", params![server, lo, hi])?;
            tx.execute("DELETE FROM buffers WHERE network = ?1 OR (network >= ?2 AND network < ?3)", params![server, lo, hi])?;
            tx.execute("DELETE FROM sessions WHERE server = ?1", [&server])?;
            tx.commit()?;
            Ok(0)
        })?;
        Ok(())
    }

    /// Without the per-row FTS trigger the delete is a truncate, and the
    /// vacuum then only copies the small tables that are left.
    pub fn clear_logs(&self) -> Result<()> {
        // Readers wait: the trigger is dropped and the file rewritten under them.
        let _reading = self.read.lock().unwrap();
        self.write(|db| {
            let tx = db.transaction()?;
            tx.execute_batch("DROP TRIGGER messages_ad; DELETE FROM messages;")?;
            tx.execute("INSERT INTO messages_fts (messages_fts) VALUES ('delete-all')", [])?;
            tx.execute_batch(DELETE_TRIGGER)?;
            tx.commit()?;
            db.execute_batch("VACUUM")?;
            Ok(0)
        })?;
        Ok(())
    }

    /// Delete the messages older than `before` (ms); returns how many went.
    /// In small transactions, so that incoming lines are written in between.
    pub fn prune(&self, before: i64) -> Result<usize> {
        const CHUNK: usize = 2000;
        let mut total = 0;
        loop {
            let n = self.write(move |db| {
                db.execute("DELETE FROM messages WHERE id IN (SELECT id FROM messages WHERE time < ?1 ORDER BY time LIMIT ?2)", params![before, CHUNK as i64])
            })?;
            total += n;
            if n < CHUNK {
                return Ok(total);
            }
        }
    }

    pub fn buffers(&self, network: &str) -> Result<Vec<SavedBuffer>> {
        let db = self.read.lock().unwrap();
        let mut stmt = db.prepare_cached("SELECT name, kind, key, read FROM buffers WHERE network = ?1 ORDER BY folded")?;
        let rows = stmt.query_map([network], |r| Ok(SavedBuffer { name: r.get(0)?, kind: r.get(1)?, key: r.get(2)?, read: r.get(3)? }))?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Replace the saved buffer list for a connection. `fold` case-folds names.
    pub fn save_buffers(&self, network: &str, buffers: &[SavedBuffer], fold: impl Fn(&str) -> String) -> Result<()> {
        let network = network.to_string();
        let rows: Vec<(String, SavedBuffer)> = buffers.iter().map(|b| (fold(&b.name), b.clone())).collect();
        self.write(move |db| {
            let tx = db.transaction()?;
            tx.execute("DELETE FROM buffers WHERE network = ?1", [&network])?;
            for (folded, b) in &rows {
                tx.execute(
                    "INSERT OR REPLACE INTO buffers (network, folded, name, kind, key, read) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![network, folded, b.name, b.kind, b.key, b.read],
                )?;
            }
            tx.commit()?;
            Ok(rows.len())
        })?;
        Ok(())
    }

    /// Remember what a connection looks like, for [`Db::sessions`] after a restart.
    pub fn save_session(&self, network: &str, server: &str, netid: Option<&str>, info: &SessionInfo) {
        let (network, server, netid) = (network.to_string(), server.to_string(), netid.map(str::to_string));
        let info = serde_json::to_string(info).unwrap_or_default();
        self.queue(move |db| {
            db.execute(
                "INSERT INTO sessions (network, server, netid, info) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (network) DO UPDATE SET info = excluded.info",
                params![network, server, netid, info],
            )
        });
    }

    /// Remember a network the bouncer listed, and what it calls it.
    pub fn save_network(&self, network: &str, server: &str, netid: &str, name: Option<&str>) {
        let (network, server, netid, name) = (network.to_string(), server.to_string(), netid.to_string(), name.map(str::to_string));
        self.queue(move |db| {
            db.execute(
                "INSERT INTO sessions (network, server, netid, name) VALUES (?1, ?2, ?3, IFNULL(?4, '')) ON CONFLICT (network) DO UPDATE SET name = IFNULL(?4, name)",
                params![network, server, netid, name],
            )
        });
    }

    /// Forget a bouncer network that no longer exists. Its log is kept.
    pub fn forget_network(&self, network: &str) {
        let network = network.to_string();
        self.queue(move |db| {
            db.execute("DELETE FROM buffers WHERE network = ?1", [&network])?;
            db.execute("DELETE FROM sessions WHERE network = ?1", [&network])
        });
    }

    /// Forget what a server was like: its address or login now leads somewhere else.
    pub fn forget_sessions(&self, server: &str) {
        let server = server.to_string();
        self.queue(move |db| db.execute("DELETE FROM sessions WHERE server = ?1", [&server]));
    }

    /// Every connection as it was when last up.
    pub fn sessions(&self) -> Result<Vec<SavedSession>> {
        let mut out = {
            let db = self.read.lock().unwrap();
            let mut stmt = db.prepare_cached("SELECT network, server, netid, name, info FROM sessions ORDER BY network")?;
            let rows = stmt.query_map([], |r| {
                let info = serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default();
                Ok(SavedSession { network: r.get(0)?, server: r.get(1)?, netid: r.get(2)?, name: r.get(3)?, info, buffers: Vec::new() })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for s in &mut out {
            s.buffers = self.buffers(&s.network)?;
        }
        Ok(out)
    }

    /// The bouncer networks a server had when last seen.
    pub fn known_networks(&self, server: &str) -> Vec<String> {
        let db = self.read.lock().unwrap();
        let read = || -> rusqlite::Result<Vec<String>> {
            let mut stmt = db.prepare_cached("SELECT netid FROM sessions WHERE server = ?1 AND netid IS NOT NULL ORDER BY network")?;
            let rows = stmt.query_map([server], |r| r.get(0))?;
            rows.collect()
        };
        read().unwrap_or_default()
    }

    pub fn sts_policy(&self, host: &str) -> Option<StsPolicy> {
        let db = self.read.lock().unwrap();
        let row: Option<(i64, i64)> = db
            .query_row("SELECT port, expires FROM sts WHERE host = ?1", [host.to_ascii_lowercase()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten();
        let (port, expires) = row?;
        (expires > now_ms()).then_some(StsPolicy { port: port as u16, expires })
    }

    /// Record (or with `duration_secs == 0`, drop) a host's STS policy.
    /// Returns once it is stored, so the next `sts_policy` sees it.
    pub fn set_sts_policy(&self, host: &str, port: u16, duration_secs: i64) {
        let host = host.to_ascii_lowercase();
        let res = self.write(move |db| {
            if duration_secs <= 0 {
                db.execute("DELETE FROM sts WHERE host = ?1", [host])
            } else {
                db.execute("INSERT OR REPLACE INTO sts (host, port, expires) VALUES (?1, ?2, ?3)", params![host, port, now_ms() + duration_secs * 1000])
            }
        });
        if let Err(e) = res {
            log::warn!("saving STS policy failed: {e}");
        }
    }
}

/// The bounds (from, up to but not including) of the names a server's
/// bouncer networks log under, `<server>/<id>`. A range is served by an
/// index where `LIKE` is not, and takes the id literally.
fn child_networks(server: &str) -> (String, String) {
    // '0' is the character after '/'.
    (format!("{server}/"), format!("{server}0"))
}

/// A search's SQL and arguments. Only the filters in use are written out,
/// so that each can be served by an index.
fn search_sql(q: &SearchQuery, fts: Option<String>) -> (String, Vec<Value>) {
    let mut args: Vec<Value> = Vec::new();
    let mut arg = |v: Value| {
        args.push(v);
        format!("?{}", args.len())
    };
    let mut sql = String::from("SELECT m.network, m.target, m.raw FROM ");
    match fts {
        Some(words) => sql += &format!("messages_fts f JOIN messages m ON m.id = f.rowid WHERE messages_fts MATCH {}", arg(words.into())),
        None => sql += "messages m WHERE m.command IN ('PRIVMSG', 'NOTICE')",
    }
    if let Some(network) = &q.network {
        let (lo, hi) = child_networks(network);
        sql += &format!(" AND (m.network = {} OR (m.network >= {} AND m.network < {}))", arg(network.clone().into()), arg(lo.into()), arg(hi.into()));
    }
    if let Some(target) = &q.target {
        sql += &format!(" AND m.target = {}", arg(target.clone().into()));
    }
    if let Some(from) = &q.from {
        sql += &format!(" AND m.nick = {} COLLATE NOCASE", arg(from.clone().into()));
    }
    if let Some(before) = q.before {
        sql += &format!(" AND m.time < {}", arg(before.into()));
    }
    if let Some(after) = q.after {
        sql += &format!(" AND m.time > {}", arg(after.into()));
    }
    sql += &format!(" ORDER BY m.time DESC LIMIT {}", arg((q.limit as i64).into()));
    (sql, args)
}

fn write_loop(mut db: Connection, rx: mpsc::Receiver<Write>) {
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        while batch.len() < 500 {
            match rx.try_recv() {
                Ok(w) => batch.push(w),
                Err(_) => break,
            }
        }
        let mut acks = Vec::new();
        let mut closing = false;
        let mut lines = Vec::new();
        let commit = |db: &mut Connection, lines: &mut Vec<Write>| {
            if !lines.is_empty() {
                if let Err(e) = apply(db, std::mem::take(lines)) {
                    log::error!("writing message log failed: {e}");
                }
            }
        };
        for w in batch {
            match w {
                Write::Flush(ack) => acks.push(ack),
                Write::Close(ack) => {
                    acks.push(ack);
                    closing = true;
                }
                // What was queued before a job is on disk before it runs.
                Write::Job(job, ack) => {
                    commit(&mut db, &mut lines);
                    let _ = ack.send(job(&mut db));
                }
                w => lines.push(w),
            }
        }
        commit(&mut db, &mut lines);
        if closing {
            // Closed before the acks, so the files are free once close() returns.
            drop(db);
            for ack in acks {
                let _ = ack.send(());
            }
            return;
        }
        for ack in acks {
            let _ = ack.send(());
        }
    }
}

fn apply(db: &mut Connection, batch: Vec<Write>) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    {
        let mut insert = tx.prepare_cached(INSERT)?;
        let mut near = tx.prepare_cached(NEAR)?;
        let mut redact = tx.prepare_cached("DELETE FROM messages WHERE network = ?1 AND msgid = ?2")?;
        let mut rename = tx.prepare_cached("UPDATE messages SET target = ?3 WHERE network = ?1 AND target = ?2")?;
        for w in batch {
            match w {
                Write::Log(e) => {
                    let r = Row::of(e.msg);
                    insert.execute(params![e.network, e.target, r.time, r.msgid, r.nick, r.msg.command, r.text, r.raw])?;
                }
                Write::Page { network, target, msgs } => {
                    // Only against what was there before: a page may repeat a line because it was said twice.
                    let last: i64 = tx.query_row("SELECT IFNULL(MAX(id), 0) FROM messages", [], |r| r.get(0))?;
                    for msg in msgs {
                        let r = Row::of(msg);
                        let same = near
                            .query_map(params![network, target, r.time - SAME_LINE_MS, r.time + SAME_LINE_MS, last, r.nick, r.msg.command, r.text], |row| {
                                Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))
                            })?
                            .filter_map(|x| x.ok())
                            .any(|(msgid, raw)| r.repeats(msgid.as_deref(), &raw));
                        if !same {
                            insert.execute(params![network, target, r.time, r.msgid, r.nick, r.msg.command, r.text, r.raw])?;
                        }
                    }
                }
                Write::Redact { network, msgid } => {
                    redact.execute(params![network, msgid])?;
                }
                Write::Rename { network, from, to } => {
                    rename.execute(params![network, from, to])?;
                }
                Write::Job(..) | Write::Flush(_) | Write::Close(_) => {}
            }
        }
    }
    tx.commit()
}

const INSERT: &str = "INSERT OR IGNORE INTO messages (network, target, time, msgid, nick, command, text, raw)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";

/// Lines that may be the same as one from history: `+id` keeps SQLite on the time index.
const NEAR: &str = "SELECT msgid, raw FROM messages
     WHERE network = ?1 AND target = ?2 AND time > ?3 AND time < ?4 AND +id <= ?5 AND nick = ?6 AND command = ?7 AND text = ?8";

/// How far apart the live and the logged copy of a line can be. Bouncers that
/// log to text files keep whole seconds.
const SAME_LINE_MS: i64 = 3000;

/// A message as the log stores it.
struct Row {
    msg: Message,
    time: i64,
    msgid: Option<String>,
    nick: String,
    text: String,
    raw: String,
}

impl Row {
    fn of(mut msg: Message) -> Row {
        let time = msg.tag("time").and_then(parse_ms).unwrap_or_else(now_ms);
        msg.tags.entry("time".into()).or_insert_with(|| format_ms(time));
        Row {
            time,
            msgid: msg.tag("msgid").map(str::to_string),
            nick: msg.source.as_ref().map(|s| s.nick.clone()).unwrap_or_default(),
            text: searchable_text(&msg),
            raw: serde_json::to_string(&msg).unwrap_or_default(),
            msg,
        }
    }

    /// Whether a line logged close by, with the same sender, command and text, is this one.
    fn repeats(&self, msgid: Option<&str>, raw: &str) -> bool {
        if let (Some(a), Some(b)) = (self.msgid.as_deref(), msgid) {
            return a == b;
        }
        match self.msg.command.as_str() {
            // The text says it all, or (JOIN) the rest depends on what the server was asked for.
            "PRIVMSG" | "NOTICE" | "JOIN" | "QUIT" => true,
            "TAGMSG" => serde_json::from_str::<Message>(raw).is_ok_and(|m| {
                let react = |m: &Message| (m.tag("+draft/react").map(str::to_string), m.tag("+draft/reply").map(str::to_string));
                react(&m) == react(&self.msg)
            }),
            _ => serde_json::from_str::<Message>(raw).is_ok_and(|m| m.params == self.msg.params),
        }
    }
}

/// The plain text of a message body, for indexing.
fn searchable_text(m: &Message) -> String {
    match m.command.as_str() {
        "PRIVMSG" | "NOTICE" => {
            let body = m.param(1);
            let body = body.strip_prefix("\x01ACTION ").map(|b| b.trim_end_matches('\x01')).unwrap_or(body);
            strip_formatting(body)
        }
        "TOPIC" => strip_formatting(m.param(1)),
        "PART" | "KICK" => strip_formatting(m.params.last().map(String::as_str).unwrap_or("")),
        _ => String::new(),
    }
}

/// Remove mIRC formatting codes.
pub fn strip_formatting(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x02' | '\x0f' | '\x11' | '\x16' | '\x1d' | '\x1e' | '\x1f' => {}
            '\x03' => {
                let mut fg = false;
                for _ in 0..2 {
                    if chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                        chars.next();
                        fg = true;
                    }
                }
                let mut look = chars.clone();
                if fg && look.next() == Some(',') && look.peek().is_some_and(|c| c.is_ascii_digit()) {
                    chars.next();
                    for _ in 0..2 {
                        if chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                            chars.next();
                        }
                    }
                }
            }
            '\x04' => {
                let hex = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let snapshot = it.clone();
                    let got: String = snapshot.take(6).collect();
                    if got.len() == 6 && got.chars().all(|c| c.is_ascii_hexdigit()) {
                        for _ in 0..6 {
                            it.next();
                        }
                        true
                    } else {
                        false
                    }
                };
                if hex(&mut chars) {
                    let mut look = chars.clone();
                    if look.next() == Some(',') {
                        let rest: String = look.take(6).collect();
                        if rest.len() == 6 && rest.chars().all(|c| c.is_ascii_hexdigit()) {
                            chars.next();
                            hex(&mut chars);
                        }
                    }
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Turn user input into an FTS5 query: every word must match, the last one as
/// a prefix so results appear while typing.
fn fts_query(input: &str) -> Option<String> {
    let words: Vec<String> = input
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '#' && c != '@'))
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    if words.is_empty() {
        return None;
    }
    let mut q = words.join(" ");
    q.push('*');
    Some(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn privmsg(time: &str, nick: &str, target: &str, text: &str, msgid: Option<&str>) -> Message {
        let mut raw = format!("@time={time}");
        if let Some(id) = msgid {
            raw.push_str(&format!(";msgid={id}"));
        }
        raw.push_str(&format!(" :{nick}!u@h PRIVMSG {target} :{text}"));
        Message::parse(&raw).unwrap()
    }

    fn log(db: &Db, target: &str, msg: Message) {
        db.log(LogEntry { network: "srv".into(), target: target.into(), msg });
    }

    #[cfg(unix)]
    #[test]
    fn the_database_files_are_private_even_when_an_older_build_left_them_readable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_util::TempDir::new();
        let path = dir.path().join("hearth.db");
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let db = Db::open(&path).unwrap();
        log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "hello", None));
        db.flush();
        for name in ["hearth.db", "hearth.db-wal", "hearth.db-shm"] {
            let mode = std::fs::metadata(dir.path().join(name)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }
    }

    #[test]
    fn logs_pages_and_searches() {
        let db = Db::memory().unwrap();
        log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "hello \x02world\x02", Some("m1")));
        log(&db, "#a", privmsg("2026-01-01T00:00:02.000Z", "bob", "#a", "\x01ACTION waves at everyone\x01", Some("m2")));
        log(&db, "#a", privmsg("2026-01-01T00:00:02.000Z", "bob", "#a", "duplicate id", Some("m2")));
        log(&db, "#b", privmsg("2026-01-01T00:00:03.000Z", "cat", "#b", "worldly things", None));
        db.flush();

        let all = db.history("srv", "#a", None, 10).unwrap();
        assert_eq!(all.len(), 2, "duplicate msgid is ignored");
        assert_eq!(all[0].tag("msgid"), Some("m1"));

        let before = db.history("srv", "#a", parse_ms("2026-01-01T00:00:02.000Z"), 10).unwrap();
        assert_eq!(before.len(), 1);
        let after = db.history_after("srv", "#a", parse_ms("2026-01-01T00:00:01.000Z").unwrap(), 10).unwrap();
        assert_eq!(after.len(), 1);

        let hits = db.search(&text("worl")).unwrap();
        assert_eq!(hits.len(), 2, "prefix match across buffers, formatting stripped");
        assert_eq!(hits[0].target, "#b", "newest first");
        let scoped = SearchQuery { network: Some("srv".into()), target: Some("#a".into()), ..text("waves") };
        assert_eq!(db.search(&scoped).unwrap().len(), 1);
        assert!(db.search(&text("   ")).unwrap().is_empty());
        assert!(db.search(&text("\"unbalanced")).is_ok());

        db.redact("srv", "m1");
        db.flush();
        assert_eq!(db.history("srv", "#a", None, 10).unwrap().len(), 1);
        assert!(db.search(&text("hello")).unwrap().is_empty());
    }

    fn text(t: &str) -> SearchQuery {
        SearchQuery { text: t.into(), limit: 10, ..Default::default() }
    }

    #[test]
    fn search_filters() {
        let db = Db::memory().unwrap();
        log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "Ann", "#a", "deploy one", None));
        log(&db, "#a", privmsg("2026-01-01T00:00:02.000Z", "bob", "#a", "deploy two", None));
        log(&db, "#b", privmsg("2026-01-01T00:00:03.000Z", "ann", "#b", "deploy three", None));
        log(&db, "#b", privmsg("2026-01-01T00:00:04.000Z", "ann", "#b", "unrelated", None));
        db.flush();
        let texts = |q: SearchQuery| db.search(&q).unwrap().iter().map(|h| h.msg.param(1).to_string()).collect::<Vec<_>>();

        assert_eq!(texts(SearchQuery { from: Some("ANN".into()), ..text("deploy") }), ["deploy three", "deploy one"]);
        let t2 = parse_ms("2026-01-01T00:00:02.000Z");
        assert_eq!(texts(SearchQuery { before: t2, ..text("deploy") }), ["deploy one"]);
        assert_eq!(texts(SearchQuery { after: t2, ..text("deploy") }), ["deploy three"]);
        // Paging: the next page starts before the oldest hit so far.
        let page = SearchQuery { limit: 2, ..text("deploy") };
        assert_eq!(texts(page.clone()), ["deploy three", "deploy two"]);
        assert_eq!(texts(SearchQuery { before: t2, ..page }), ["deploy one"]);
        // Filters alone list everything they match; no filters at all, nothing.
        assert_eq!(texts(SearchQuery { from: Some("ann".into()), target: Some("#b".into()), ..text("") }), ["unrelated", "deploy three"]);
        assert!(texts(text("")).is_empty());
    }

    #[test]
    fn a_page_of_history_is_logged_without_repeating_what_is_there() {
        let db = Db::memory().unwrap();
        let parse = |raw: &str| Message::parse(raw).unwrap();
        // Received live, to the millisecond; the bouncer's text log keeps whole seconds and has no ids.
        log(&db, "#a", privmsg("2026-01-01T00:00:05.700Z", "ann", "#a", "live", None));
        log(&db, "#a", parse("@time=2026-01-01T00:00:06.200Z :op!u@h MODE #a +o ann"));
        log(&db, "#a", parse("@time=2026-01-01T00:00:06.300Z :bob!u@h JOIN #a acct :Bob"));
        log(&db, "#a", privmsg("2026-01-01T00:00:07.000Z", "ann", "#a", "sent without echo", None));
        let page = vec![
            privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "missed", None),
            // Said twice within a second: both are kept.
            privmsg("2026-01-01T00:00:02.000Z", "bob", "#a", "ha", None),
            privmsg("2026-01-01T00:00:02.000Z", "bob", "#a", "ha", None),
            privmsg("2026-01-01T00:00:05.000Z", "ann", "#a", "live", None),
            parse("@time=2026-01-01T00:00:06.000Z :op!u@h MODE #a +o ann"),
            parse("@time=2026-01-01T00:00:06.000Z :op!u@h MODE #a +o bob"),
            parse("@time=2026-01-01T00:00:06.000Z :bob!u@h JOIN #a"),
            privmsg("2026-01-01T00:00:07.400Z", "ann", "#a", "sent without echo", Some("m1")),
            parse("@time=2026-01-01T00:00:08.000Z :bob!u@h QUIT :bye"),
        ];
        let lines = |db: &Db| -> Vec<String> {
            db.history("srv", "#a", None, 50).unwrap().iter().map(|m| format!("{} {}", m.command, m.params.last().unwrap())).collect()
        };
        let want = ["missed", "ha", "ha", "live"].map(|t| format!("PRIVMSG {t}"));
        for round in 0..2 {
            db.log_page("srv", "#a", page.clone());
            let got = lines(&db);
            assert_eq!(got[..4], want, "round {round}");
            assert_eq!(got.len(), 9, "round {round}: {got:?}");
            assert_eq!(got.iter().filter(|l| l.starts_with("MODE")).count(), 2);
            assert_eq!(got.iter().filter(|l| l.starts_with("JOIN")).count(), 1);
            assert_eq!(got.last().unwrap(), "QUIT bye");
        }
        // Another buffer's lines are its own.
        db.log_page("srv", "#b", vec![privmsg("2026-01-01T00:00:05.000Z", "ann", "#b", "live", None)]);
        assert_eq!(db.history("srv", "#b", None, 10).unwrap().len(), 1);
        db.set_logging(false);
        db.log_page("srv", "#c", page);
        assert!(db.history("srv", "#c", None, 10).unwrap().is_empty());
    }

    #[test]
    fn sessions_remember_each_connection_and_its_buffers() {
        let db = Db::memory().unwrap();
        let info = SessionInfo { nick: "me".into(), caps: vec!["batch".into()], isupport: BTreeMap::from([("NETWORK".into(), "Libera".into())]) };
        db.save_session("srv", "srv", None, &SessionInfo::default());
        // Listed by the bouncer before it was ever connected, then connected; a later update may leave out the name.
        db.save_network("srv/1", "srv", "1", Some("libera"));
        db.save_session("srv/1", "srv", Some("1"), &info);
        db.save_network("srv/1", "srv", "1", None);
        db.save_network("srv/2", "srv", "2", Some("oftc"));
        db.save_session("other", "other", None, &info);
        db.save_buffers("srv/1", &[SavedBuffer { name: "#A".into(), kind: "channel".into(), key: String::new(), read: 42 }], |s| s.to_lowercase()).unwrap();
        let all = db.sessions().unwrap();
        assert_eq!(
            all.iter().map(|s| (s.network.as_str(), s.name.as_str())).collect::<Vec<_>>(),
            [("other", ""), ("srv", ""), ("srv/1", "libera"), ("srv/2", "oftc")]
        );
        assert_eq!(all[2].info, info);
        assert_eq!((all[2].buffers[0].name.as_str(), all[2].buffers[0].read), ("#A", 42));
        assert_eq!(db.known_networks("srv"), ["1", "2"]);

        db.forget_network("srv/1");
        db.flush();
        assert_eq!(db.known_networks("srv"), ["2"]);
        assert!(db.buffers("srv/1").unwrap().is_empty());
        db.forget_server("srv").unwrap();
        assert_eq!(db.sessions().unwrap().len(), 1);
        db.forget_sessions("other");
        db.flush();
        assert!(db.sessions().unwrap().is_empty());
    }

    #[test]
    fn the_newest_time_is_per_network() {
        let db = Db::memory().unwrap();
        assert_eq!(db.last_time("srv", i64::MAX), None);
        log(&db, "#a", privmsg("2026-01-01T00:00:05.250Z", "ann", "#a", "newest", None));
        log(&db, "#b", privmsg("2026-01-01T00:00:01.000Z", "bob", "#b", "older", None));
        db.log(LogEntry { network: "other".into(), target: "#a".into(), msg: privmsg("2026-02-01T00:00:00.000Z", "cat", "#a", "elsewhere", None) });
        assert_eq!(db.last_time("srv", i64::MAX), parse_ms("2026-01-01T00:00:05.250Z"));
        assert_eq!(db.last_time("srv", parse_ms("2026-01-01T00:00:02.000Z").unwrap()), parse_ms("2026-01-01T00:00:01.000Z"));
        assert_eq!(db.last_time("none", i64::MAX), None);
    }

    #[test]
    fn renamed_channels_keep_their_log() {
        let db = Db::memory().unwrap();
        log(&db, "#old", privmsg("2026-01-01T00:00:01.000Z", "ann", "#old", "before", None));
        db.rename_target("srv", "#old", "#new");
        log(&db, "#new", privmsg("2026-01-01T00:00:02.000Z", "ann", "#new", "after", None));
        db.flush();
        assert!(db.history("srv", "#old", None, 10).unwrap().is_empty());
        let texts: Vec<_> = db.history("srv", "#new", None, 10).unwrap().iter().map(|m| m.param(1).to_string()).collect();
        assert_eq!(texts, ["before", "after"]);
    }

    #[test]
    fn logging_can_be_disabled() {
        let db = Db::memory().unwrap();
        db.set_logging(false);
        log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "secret", None));
        db.set_logging(true);
        db.flush();
        assert!(db.history("srv", "#a", None, 10).unwrap().is_empty());
    }

    #[test]
    fn saves_buffers_and_sts() {
        let db = Db::memory().unwrap();
        let bufs = vec![
            SavedBuffer { name: "#Rust".into(), kind: "channel".into(), key: "k".into(), read: 0 },
            SavedBuffer { name: "Ann".into(), kind: "query".into(), key: String::new(), read: 0 },
        ];
        db.save_buffers("srv", &bufs, |s| s.to_lowercase()).unwrap();
        let back = db.buffers("srv").unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].name, "#Rust");
        assert_eq!(back[0].key, "k");

        assert!(db.sts_policy("irc.example").is_none());
        db.set_sts_policy("IRC.example", 6697, 3600);
        assert_eq!(db.sts_policy("irc.example").unwrap().port, 6697);
        db.set_sts_policy("irc.example", 6697, 0);
        assert!(db.sts_policy("irc.example").is_none());
    }

    #[test]
    fn only_the_writer_thread_can_change_the_database() {
        let dir = crate::test_util::TempDir::new();
        for db in [Db::memory().unwrap(), Db::open(&dir.path().join("hearth.db")).unwrap()] {
            assert!(db.read.lock().unwrap().execute("DELETE FROM sts", []).is_err(), "the read connection is read-only");
            // Everything that changes the database still works, and in the order it was asked for.
            log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "queued before the delete", None));
            db.forget_server("srv").unwrap();
            log(&db, "#a", privmsg("2026-01-01T00:00:02.000Z", "ann", "#a", "queued after it", None));
            let texts: Vec<_> = db.history("srv", "#a", None, 10).unwrap().iter().map(|m| m.param(1).to_string()).collect();
            assert_eq!(texts, ["queued after it"]);
            db.save_buffers("srv", &[SavedBuffer { name: "#a".into(), kind: "channel".into(), key: String::new(), read: 0 }], |s| s.to_lowercase()).unwrap();
            assert_eq!(db.buffers("srv").unwrap().len(), 1);
            db.set_sts_policy("irc.example", 6697, 60);
            assert!(db.sts_policy("irc.example").is_some());
            db.clear_logs().unwrap();
            assert!(db.history("srv", "#a", None, 10).unwrap().is_empty());
            db.close();
            assert!(db.clear_logs().is_err(), "a closed log reports it");
        }
    }

    #[test]
    fn reads_see_writes_that_are_still_queued() {
        let db = Db::memory().unwrap();
        log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "queued", None));
        assert_eq!(db.history("srv", "#a", None, 10).unwrap().len(), 1);
        log(&db, "#a", privmsg("2026-01-01T00:00:02.000Z", "ann", "#a", "queued too", None));
        assert_eq!(db.history_after("srv", "#a", 0, 10).unwrap().len(), 2);
        log(&db, "#a", privmsg("2026-01-01T00:00:03.000Z", "ann", "#a", "needle", None));
        assert_eq!(db.search(&text("needle")).unwrap().len(), 1);
    }

    #[test]
    fn bouncer_child_networks_are_found_by_their_server() {
        let db = Db::memory().unwrap();
        db.log(LogEntry { network: "soju/1".into(), target: "#a".into(), msg: privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "needle", None) });
        db.log(LogEntry { network: "other".into(), target: "#a".into(), msg: privmsg("2026-01-01T00:00:02.000Z", "ann", "#a", "needle", None) });
        db.flush();
        let networks = |q: SearchQuery| db.search(&q).unwrap().into_iter().map(|h| h.network).collect::<Vec<_>>();
        assert_eq!(networks(SearchQuery { network: Some("soju".into()), ..text("needle") }), ["soju/1"]);
        db.forget_server("soju").unwrap();
        assert_eq!(networks(text("needle")), ["other"]);
    }

    #[test]
    fn a_server_id_is_taken_literally_and_only_its_own_networks_match() {
        let db = Db::memory().unwrap();
        for network in ["soju", "soju/1", "soju-2", "sojuX", "s%ju/1", "SOJU/9"] {
            db.log(LogEntry { network: network.into(), target: "#a".into(), msg: privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "needle", None) });
        }
        let networks = |server: &str| {
            let q = SearchQuery { network: Some(server.into()), ..text("needle") };
            let mut found: Vec<_> = db.search(&q).unwrap().into_iter().map(|h| h.network).collect();
            found.sort();
            found
        };
        assert_eq!(networks("soju"), ["soju", "soju/1"]);
        assert_eq!(networks("s%ju"), ["s%ju/1"]);
        db.forget_server("s%ju").unwrap();
        assert_eq!(networks("soju"), ["soju", "soju/1"], "a wildcard in an id deletes nothing else");
        db.forget_server("soju").unwrap();
        let left: Vec<_> = db.search(&text("needle")).unwrap().into_iter().map(|h| h.network).collect();
        assert_eq!(left.len(), 3, "{left:?}");
    }

    #[test]
    fn pruning_deletes_only_what_is_older_and_search_follows() {
        let db = Db::memory().unwrap();
        for i in 0..4500 {
            log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", &format!("old {i}"), None));
        }
        log(&db, "#a", privmsg("2026-03-01T00:00:00.000Z", "ann", "#a", "kept line", None));
        let cut = parse_ms("2026-02-01T00:00:00.000Z").unwrap();
        assert_eq!(db.prune(cut).unwrap(), 4500, "more than one chunk");
        assert_eq!(db.prune(cut).unwrap(), 0);
        let left: Vec<_> = db.history("srv", "#a", None, 10).unwrap().iter().map(|m| m.param(1).to_string()).collect();
        assert_eq!(left, ["kept line"]);
        assert!(db.search(&text("old")).unwrap().is_empty(), "the text index forgot them too");
        assert_eq!(db.search(&text("kept")).unwrap().len(), 1);
        let p = plan(&db, "SELECT id FROM messages WHERE time < ?1 ORDER BY time LIMIT ?2", vec![cut.into(), 10.into()]);
        assert!(p.contains("messages_by_time"), "{p}");
    }

    /// The query plan, one step per line.
    fn plan(db: &Db, sql: &str, args: Vec<Value>) -> String {
        let read = db.read.lock().unwrap();
        let mut stmt = read.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let steps: Vec<String> = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(3)).unwrap().map(|r| r.unwrap()).collect();
        steps.join("\n")
    }

    fn search_plan(db: &Db, q: SearchQuery) -> String {
        let (sql, args) = search_sql(&q, fts_query(&q.text));
        plan(db, &sql, args)
    }

    #[test]
    fn searches_and_history_are_served_by_indexes() {
        let db = Db::memory().unwrap();
        let list = |q: SearchQuery| search_plan(&db, SearchQuery { limit: 50, ..q });
        let no_scan = |p: &str| assert!(!p.contains("SCAN m") && !p.contains("TEMP B-TREE"), "{p}");

        // Everything a nick said, newest first: no scan and no sort.
        let p = list(SearchQuery { from: Some("Ann".into()), ..Default::default() });
        assert!(p.contains("USING INDEX messages_by_nick (nick=?)"), "{p}");
        no_scan(&p);
        let p = list(SearchQuery { from: Some("Ann".into()), after: Some(5), before: Some(9), ..Default::default() });
        assert!(p.contains("USING INDEX messages_by_nick (nick=? AND time>? AND time<?)"), "{p}");

        // A time window alone.
        let p = list(SearchQuery { after: Some(5), ..Default::default() });
        assert!(p.contains("USING INDEX messages_by_time (time>?)"), "{p}");
        no_scan(&p);

        // One buffer.
        let p = list(SearchQuery { network: Some("srv".into()), target: Some("#a".into()), before: Some(9), ..Default::default() });
        assert!(p.contains("USING INDEX messages_by_target (network=? AND target=? AND time<?)"), "{p}");
        assert!(!p.contains("SCAN m"), "{p}");

        // A server and its bouncer networks: an equality and a range, where LIKE was a scan.
        let (sql, args) = search_sql(&SearchQuery { network: Some("srv".into()), target: Some("#a".into()), limit: 50, ..Default::default() }, None);
        assert!(!sql.contains("LIKE"), "{sql}");
        let p = plan(&db, &sql, args);
        assert!(p.contains("messages_by_target (network=? AND target=?)") && p.contains("messages_by_target (network>? AND network<?)"), "{p}");
        assert!(!p.contains("SCAN m"), "{p}");

        // Full text: the index finds the rows, the table is read by rowid.
        let p = list(SearchQuery { from: Some("ann".into()), ..text("deploy") });
        assert!(p.contains("VIRTUAL TABLE INDEX") && p.contains("SEARCH m USING INTEGER PRIMARY KEY (rowid=?)"), "{p}");

        let p = plan(&db, PAGE, vec!["srv".to_string().into(), "#a".to_string().into(), 5.into(), 5.into(), 50.into()]);
        assert!(p.contains("USING INDEX messages_by_target (network=? AND target=?"), "{p}");
        no_scan(&p);

        for sql in [HISTORY_BEFORE, HISTORY_AFTER] {
            let p = plan(&db, sql, vec!["srv".to_string().into(), "#a".to_string().into(), 5.into(), 50.into()]);
            assert!(p.contains("USING INDEX messages_by_target (network=? AND target=? AND time"), "{p}");
            no_scan(&p);
        }
    }

    /// The tables as v0.2.0 made them.
    const SCHEMA_0_2: &str = "
        PRAGMA journal_mode = WAL;
        CREATE TABLE messages (id INTEGER PRIMARY KEY, network TEXT NOT NULL, target TEXT NOT NULL, time INTEGER NOT NULL, msgid TEXT,
            nick TEXT NOT NULL, command TEXT NOT NULL, text TEXT NOT NULL, raw TEXT NOT NULL);
        CREATE INDEX messages_by_target ON messages (network, target, time);
        CREATE UNIQUE INDEX messages_by_msgid ON messages (network, msgid) WHERE msgid IS NOT NULL;
        CREATE VIRTUAL TABLE messages_fts USING fts5 (text, content = 'messages', content_rowid = 'id', tokenize = 'unicode61 remove_diacritics 2');
        CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text); END;
        CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
            INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text); END;
        CREATE TABLE buffers (network TEXT NOT NULL, folded TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (network, folded));
        CREATE TABLE sts (host TEXT PRIMARY KEY, port INTEGER NOT NULL, expires INTEGER NOT NULL);";

    #[test]
    fn a_database_from_the_previous_release_gains_the_indexes_and_keeps_its_rows() {
        let dir = crate::test_util::TempDir::new();
        let path = dir.path().join("hearth.db");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(SCHEMA_0_2).unwrap();
            for (i, nick) in ["Ann", "bob", "ann"].iter().enumerate() {
                let msg = privmsg(&format!("2026-01-01T00:00:0{i}.000Z"), nick, "#a", &format!("deploy {i}"), None);
                let time = parse_ms(msg.tag("time").unwrap()).unwrap();
                old.execute(
                    "INSERT INTO messages (network, target, time, msgid, nick, command, text, raw) VALUES ('srv', '#a', ?1, NULL, ?2, 'PRIVMSG', ?3, ?4)",
                    params![time, nick, msg.param(1), serde_json::to_string(&msg).unwrap()],
                )
                .unwrap();
            }
            old.execute("INSERT INTO buffers (network, folded, name, kind) VALUES ('srv', '#a', '#A', 'channel')", []).unwrap();
            old.execute("INSERT INTO sts (host, port, expires) VALUES ('irc.example', 6697, ?1)", [now_ms() + 60_000]).unwrap();
        }
        let db = Db::open(&path).unwrap();
        let indexes: Vec<String> = {
            let read = db.read.lock().unwrap();
            let mut stmt = read.prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'messages'").unwrap();
            let names = stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
            names
        };
        assert!(indexes.contains(&"messages_by_time".to_string()) && indexes.contains(&"messages_by_nick".to_string()), "{indexes:?}");
        assert_eq!(db.history("srv", "#a", None, 10).unwrap().len(), 3);
        assert_eq!(db.search(&SearchQuery { from: Some("ANN".into()), ..text("deploy") }).unwrap().len(), 2);
        assert_eq!(db.search(&SearchQuery { from: Some("ann".into()), limit: 10, ..Default::default() }).unwrap().len(), 2);
        assert_eq!((db.buffers("srv").unwrap()[0].name.as_str(), db.buffers("srv").unwrap()[0].read), ("#A", 0));
        assert!(db.sessions().unwrap().is_empty());
        assert_eq!(db.sts_policy("irc.example").unwrap().port, 6697);
        // New lines land beside the old ones, and the old ones can still be deleted.
        log(&db, "#a", privmsg("2026-01-01T00:00:09.000Z", "cat", "#a", "deploy again", None));
        assert_eq!(db.search(&text("deploy")).unwrap().len(), 4);
        db.forget_server("srv").unwrap();
        assert!(db.search(&text("deploy")).unwrap().is_empty());
        db.close();
    }

    #[test]
    fn stamps_messages_without_a_time_tag_and_keeps_the_stored_shape() {
        let db = Db::memory().unwrap();
        let before = now_ms();
        let msg = Message::parse(":ann!u@h PRIVMSG #a :no time tag").unwrap();
        log(&db, "#a", msg.clone());
        let back = db.history("srv", "#a", None, 10).unwrap().remove(0);
        assert!(msg.tag("time").is_none(), "the caller's message is untouched");
        assert!(parse_ms(back.tag("time").unwrap()).unwrap() >= before);
        assert_eq!(back.source, Some(crate::irc::message::Source { nick: "ann".into(), user: Some("u".into()), host: Some("h".into()) }));
    }

    #[test]
    fn clearing_the_log_leaves_search_working_for_what_comes_after() {
        let db = Db::memory().unwrap();
        for i in 0..1000 {
            log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", &format!("old {i}"), None));
        }
        db.clear_logs().unwrap();
        assert!(db.search(&text("old")).unwrap().is_empty());
        log(&db, "#a", privmsg("2026-01-01T00:00:02.000Z", "ann", "#a", "fresh line", None));
        assert_eq!(db.search(&text("fresh")).unwrap().len(), 1);
        // The delete trigger is back, so the index follows deletions again.
        db.forget_server("srv").unwrap();
        assert!(db.search(&text("fresh")).unwrap().is_empty());
    }

    #[test]
    fn opens_and_reopens_a_file_database() {
        let dir = crate::test_util::TempDir::new();
        let path = dir.path().join("nested").join("hearth.db");
        let db = Db::open(&path).unwrap();
        log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "persisted", None));
        db.set_sts_policy("irc.example", 6697, 60);
        db.close();
        let again = Db::open(&path).unwrap();
        assert_eq!(again.history("srv", "#a", None, 10).unwrap().len(), 1);
        assert_eq!(again.search(&text("persist")).unwrap().len(), 1);
        assert_eq!(again.sts_policy("irc.example").unwrap().port, 6697);
        again.clear_logs().unwrap();
        assert!(again.history("srv", "#a", None, 10).unwrap().is_empty());
        assert!(again.search(&text("persist")).unwrap().is_empty());
        again.close();
    }

    #[test]
    fn a_closed_log_drops_writes_and_fails_reads() {
        let dir = crate::test_util::TempDir::new();
        let db = Db::open(&dir.path().join("hearth.db")).unwrap();
        db.close();
        log(&db, "#a", privmsg("2026-01-01T00:00:01.000Z", "ann", "#a", "late", None));
        assert!(db.history("srv", "#a", None, 10).is_err());
        let again = Db::open(&dir.path().join("hearth.db")).unwrap();
        assert!(again.history("srv", "#a", None, 10).unwrap().is_empty());
    }

    #[test]
    fn strips_formatting() {
        assert_eq!(strip_formatting("\x0304,12red\x03 \x02b\x02 \x04ff0000,00ff00hex"), "red b hex");
        assert_eq!(strip_formatting("\x03,5"), ",5");
    }
}
