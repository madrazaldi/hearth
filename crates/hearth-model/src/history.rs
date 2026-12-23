//! Loading a buffer's past: the local log at once, then CHATHISTORY for what
//! was missed and to fill the log's holes.

use crate::buffer::{BufId, Buffer, BufferKind, Focus, Gap, HistoryState};
use crate::effect::{Effect, HistoryKind, Reply, ReqId};
use crate::incoming::history_line;
use crate::irc::{iso_time, msg_time};
use crate::state::{App, Pending};
use crate::types::{ConnStatus, IrcMessage, Line, LineType};
use crate::Conn;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistMode {
    Latest,
    Before,
    After,
}

/// Which edge of a gap a page is loaded from: `After` is its older edge
/// (scrolling down into it), `Before` its newer one (scrolling up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapFrom {
    After,
    Before,
}

/// Where a jump's "load around" request stands.
pub(crate) enum AroundStage {
    Remote,
    LocalBefore,
    LocalAfter(Vec<IrcMessage>),
}

fn line_key(l: &Line) -> String {
    l.msgid.clone().unwrap_or_else(|| format!("{}|{:?}|{}|{}", l.time, l.kind, l.nick, l.text))
}

/// `existing` plus the lines of `incoming` it doesn't already have, sorted by
/// time. Returns `None` when nothing is new.
pub fn merge_lines(existing: &[Line], incoming: Vec<Line>) -> Option<Vec<Line>> {
    if incoming.is_empty() {
        return None;
    }
    let seen: HashSet<String> = existing.iter().map(line_key).collect();
    // Lines without a msgid can differ by a few ms between the live copy and
    // the logged one (our own messages without echo-message), so also match
    // same-content lines that are close in time.
    let mut loose: HashMap<String, Vec<i64>> = HashMap::new();
    for l in existing.iter().filter(|l| l.msgid.is_none()) {
        loose.entry(format!("{:?}|{}|{}", l.kind, l.nick, l.text)).or_default().push(l.time);
    }
    let fresh: Vec<Line> = incoming
        .into_iter()
        .filter(|l| {
            if seen.contains(&line_key(l)) {
                return false;
            }
            if l.msgid.is_some() {
                return true;
            }
            !loose.get(&format!("{:?}|{}|{}", l.kind, l.nick, l.text)).is_some_and(|ts| ts.iter().any(|t| (t - l.time).abs() < 3000))
        })
        .collect();
    if fresh.is_empty() {
        return None;
    }
    let mut all: Vec<Line> = existing.iter().cloned().chain(fresh).collect();
    all.sort_by(|a, b| a.time.cmp(&b.time).then(a.id.cmp(&b.id)));
    Some(all)
}

/// Lines asked for at once while someone waits for them.
const PAGE: usize = 100;
/// Lines asked for at once when nobody does: what was missed in a buffer that isn't open.
const BIG_PAGE: usize = 1000;
/// Lines read from the local log at once.
const LOG_PAGE: usize = 200;
/// The most pages of missed lines fetched without being asked. What lies before them stays a gap until scrolled to.
const MAX_CATCHUP_PAGES: u32 = 10;
/// The most pages of older history in a row that may add no visible line (ignored senders, say).
const MAX_EMPTY_PAGES: u32 = 20;

/// How much of a buffer's past is loaded, and who vouches for it.
///
/// Lines from the local log are shown at once, but the log has holes: it only
/// holds what Hearth was running to see. So whatever came from it alone is
/// asked of the server as well, which fills the holes, once the buffer is open.
#[derive(Debug, Default)]
pub(crate) struct Past {
    /// Everything the server has since this time is loaded, `gaps` aside. `None` until it has been asked.
    synced_from: Option<i64>,
    /// Lines older than `synced_from` came from the local log.
    from_log: bool,
    /// Where the local log was read back to, and whether that was its start.
    log_from: Option<i64>,
    log_done: bool,
    /// The server has nothing older.
    server_done: bool,
    /// Requests in flight: for the newest lines, and for older ones.
    catching_up: bool,
    asking_older: bool,
    /// Someone scrolled to the top and is waiting for older lines.
    wanted: bool,
    empty_pages: u32,
    /// What was missed has been asked for since we were last in the channel.
    pub fresh: bool,
    /// Where a request for what was missed started from, until it is answered.
    unanswered: Option<Option<i64>>,
    /// The "New" divider was placed before the server said what has been read elsewhere.
    pub divider_unsure: bool,
    /// The read marker moved while offline: the server has yet to hear of it.
    pub marker_unsent: bool,
}

impl Past {
    /// The oldest lines were dropped to save memory; `first` is now the oldest.
    pub(crate) fn forget_before(&mut self, first: i64) {
        self.log_from = None;
        self.log_done = false;
        self.server_done = false;
        self.synced_from = self.synced_from.map(|t| t.max(first));
    }
}

/// Whether a line is Hearth's own remark, which no log or server has.
fn is_remark(l: &Line) -> bool {
    matches!(l.kind, LineType::Info | LineType::Error | LineType::Whois | LineType::Invite)
}

/// The times of the oldest and the newest line that history could hold.
fn oldest(b: &Buffer) -> Option<i64> {
    b.lines().iter().find(|l| !is_remark(l)).map(|l| l.time)
}

fn newest(b: &Buffer) -> Option<i64> {
    b.lines().iter().rev().find(|l| !is_remark(l)).map(|l| l.time)
}

fn remote(conn: &Conn) -> bool {
    conn.has("draft/chathistory") && conn.status == ConnStatus::Connected
}

fn chathistory_max(conn: &Conn) -> usize {
    conn.isupport.get("CHATHISTORY").and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(PAGE)
}

/// Load older lines (`Before`), or what is new since the last one.
pub(crate) fn fetch_history(app: &mut App, conn: &mut Conn, key: &str, mode: HistMode) {
    let Some(b) = conn.buf_mut(key).filter(|b| b.kind != BufferKind::Server) else { return };
    match mode {
        HistMode::Latest => catch_up(app, conn, key, None),
        HistMode::After => {
            let from = newest(b);
            catch_up(app, conn, key, from);
        }
        HistMode::Before => {
            if b.history != HistoryState::Idle {
                return;
            }
            b.past.wanted = true;
            b.past.empty_pages = 0;
            if app.settings.store_logs && !b.past.log_done {
                read_log(app, conn, key);
            } else {
                go_on(app, conn, key);
            }
        }
    }
}

// ── The local log ─────────────────────────────────────────────

/// Show the lines the local log has from before the loaded ones; the newest, if none are.
pub(crate) fn read_log(app: &mut App, conn: &mut Conn, key: &str) {
    if !app.settings.store_logs {
        return;
    }
    let conn_id = conn.id.clone();
    let Some(b) = conn.buf_mut(key).filter(|b| b.history == HistoryState::Idle && !b.past.log_done) else { return };
    let before = [b.past.log_from, oldest(b)].into_iter().flatten().min();
    let req = app.env.next_req();
    b.history = HistoryState::Loading;
    b.pending = Some(req);
    app.env.emit(Effect::LocalHistory { req, conn: conn_id, target: key.to_string(), before, after: None, limit: LOG_PAGE });
    app.pending.insert(req, Pending::Log { buf: b.id() });
}

pub(crate) fn log_read(app: &mut App, req: ReqId, id: BufId, result: Result<Reply, String>) {
    app.with_conn(&id.conn, |app, conn| {
        let now = app.now();
        let Some(b) = conn.buf_mut(&id.key) else { return };
        b.pending.take_if(|p| *p == req);
        b.history = HistoryState::Idle;
        let msgs = match result {
            Ok(Reply::Messages(msgs)) => msgs,
            _ => Vec::new(),
        };
        b.past.log_done = msgs.len() < LOG_PAGE;
        b.past.log_from = msgs.first().map(|m| msg_time(&m.tags, now)).or(b.past.log_from);
        let had = oldest(b);
        apply_history(app, conn, &id.key, &msgs);
        let b = conn.buf_mut(&id.key).unwrap();
        let first = oldest(b);
        let older = first < had || (had.is_none() && first.is_some());
        if older {
            b.past.wanted = false;
            b.past.from_log |= b.past.synced_from.is_none_or(|t| first.is_some_and(|f| f < t));
        }
        if had.is_none() && b.divider == 0 {
            b.past.divider_unsure = true;
            place_divider(app, conn, &id.key);
        }
        settle(app, conn, &id.key);
        if older || conn.buf(&id.key).is_some_and(|b| b.past.log_done || !b.past.wanted) {
            go_on(app, conn, &id.key);
        } else {
            // A whole page of lines that are not shown.
            read_log(app, conn, &id.key);
        }
        jump_if_waiting(app, conn, &id.key);
    });
}

/// Whether there is anything older left to load.
fn settle(app: &App, conn: &mut Conn, key: &str) {
    let has_server = conn.has("draft/chathistory");
    let Some(b) = conn.buf_mut(key).filter(|b| b.history != HistoryState::Loading) else { return };
    let log_done = b.past.log_done || !app.settings.store_logs;
    b.history = if log_done && (b.past.server_done || !has_server) { HistoryState::Done } else { HistoryState::Idle };
    b.touch();
}

/// Set the "New" divider of the open buffer when its unread lines only now arrived.
fn place_divider(app: &App, conn: &mut Conn, key: &str) {
    let id = conn.buf_id(key);
    if let Some(b) = conn.buf_mut(key).filter(|b| app.active.as_ref() == Some(&id) && b.divider == 0 && b.unread() > 0) {
        b.divider = b.read_marker;
        b.touch();
    }
}

fn jump_if_waiting(app: &mut App, conn: &mut Conn, key: &str) {
    let Some(b) = conn.buf_mut(key).filter(|b| b.pending.is_none()) else { return };
    if let Some((time, msgid)) = b.jump_after_pending.take() {
        continue_jump(app, conn, key, time, msgid);
    }
}

/// A buffer was opened: load a screenful if it has less, and ask again for anything that failed to arrive.
pub(crate) fn opened(app: &mut App, conn: &mut Conn, key: &str) {
    let Some(b) = conn.buf(key).filter(|b| b.kind != BufferKind::Server) else { return };
    let (few, failed) = (b.lines().len() < 30, b.past.unanswered.filter(|_| !b.past.catching_up));
    if let Some(from) = failed {
        catch_up(app, conn, key, from);
    }
    if few {
        fetch_history(app, conn, key, HistMode::Before);
    }
    go_on(app, conn, key);
}

// ── What was missed ───────────────────────────────────────────

/// Ask for what was missed in a buffer once this burst of events is handled,
/// so that the open one can go first (see [`flush_catch_ups`]).
pub(crate) fn queue_catch_up(conn: &mut Conn, key: &str) {
    let Some(b) = conn.buf_mut(key) else { return };
    b.past.fresh = true;
    // Taken now: a line that arrives live from here on says nothing about the ones before it.
    // For the same reason a request the link dropped on is asked again as it was.
    let from = b.past.unanswered.unwrap_or_else(|| newest(b));
    conn.catch_ups.retain(|(k, _)| k != key);
    conn.catch_ups.push((key.to_string(), from));
}

/// Send the queued requests, the open buffer's first: a bouncer answers one at a time.
pub(crate) fn flush_catch_ups(app: &mut App) {
    let ids: Vec<String> = app.conns.values().filter(|c| !c.catch_ups.is_empty()).map(|c| c.id.clone()).collect();
    for id in ids {
        app.with_conn(&id, flush_in);
    }
}

pub(crate) fn flush_in(app: &mut App, conn: &mut Conn) {
    let mut list = std::mem::take(&mut conn.catch_ups);
    list.sort_by_key(|(key, _)| app.active.as_ref() != Some(&conn.buf_id(key)));
    for (key, from) in list {
        catch_up(app, conn, &key, from);
    }
}

/// Ask for the lines since `from`, or for the newest page. Always the newest
/// ones first: they are what gets looked at, however much was missed.
fn catch_up(app: &mut App, conn: &mut Conn, key: &str, from: Option<i64>) {
    if !remote(conn) {
        return;
    }
    let max = chathistory_max(conn);
    let conn_id = conn.id.clone();
    let open = app.active.as_ref() == Some(&conn.buf_id(key));
    let Some(b) = conn.buf_mut(key).filter(|b| !b.past.catching_up) else { return };
    let limit = max.min(if from.is_some() && !open { BIG_PAGE } else { PAGE });
    let since = match from {
        // A second early: a bouncer's text log keeps whole seconds, so what
        // followed within the same one would count as older.
        Some(t) => format!("timestamp={}", iso_time(t - 1000)),
        None => "*".into(),
    };
    let req = app.env.next_req();
    b.past.catching_up = true;
    b.past.unanswered = Some(from);
    b.pending = Some(req);
    let line = format!("CHATHISTORY LATEST {} {since} {limit}", b.name);
    app.env.emit(Effect::History { req, conn: conn_id, kind: HistoryKind::Messages, target: b.name.clone(), line });
    app.pending.insert(req, Pending::CatchUp { buf: b.id(), from, limit });
}

/// When a page's own messages begin, and whether there may be more before
/// them. Messages sent along as context, such as reactions, don't count.
fn page_start(msgs: &[IrcMessage], limit: usize, now: i64) -> (Option<i64>, bool) {
    let mut own = msgs.iter().filter(|m| !m.tags.contains_key("draft/chathistory-context")).peekable();
    let first = own.peek().map(|m| msg_time(&m.tags, now));
    (first, own.count() >= limit)
}

pub(crate) fn caught_up(app: &mut App, req: ReqId, id: BufId, from: Option<i64>, limit: usize, result: Result<Reply, String>) {
    app.with_conn(&id.conn, |app, conn| {
        let now = app.now();
        let Some(b) = conn.buf_mut(&id.key) else { return };
        b.pending.take_if(|p| *p == req);
        b.past.catching_up = false;
        b.past.divider_unsure = false;
        let mut missed = None;
        if let Ok(Reply::Messages(msgs)) = result {
            b.past.unanswered = None;
            let (start, full) = page_start(&msgs, limit, now);
            match (from, start) {
                (Some(from), start) => {
                    b.past.synced_from.get_or_insert(from);
                    missed = start.filter(|s| full && *s > from).map(|before| Gap { after: from, before });
                }
                (None, Some(start)) if full => b.past.synced_from = Some(start),
                (None, _) => {
                    b.past.synced_from = Some(i64::MIN);
                    b.past.server_done = true;
                }
            }
            if let Some(gap) = missed.filter(|g| !b.gaps.iter().any(|x| x.after < g.before && g.after < x.before)) {
                b.gaps.push(gap);
                b.gaps.sort_by_key(|g| g.after);
            }
            let had = oldest(b);
            apply_history(app, conn, &id.key, &msgs);
            let b = conn.buf_mut(&id.key).unwrap();
            if had.is_none() && oldest(b).is_some() {
                b.past.wanted = false;
            }
            place_divider(app, conn, &id.key);
        }
        settle(app, conn, &id.key);
        // The rest of what was missed, for the unread counts and mentions.
        if let Some(gap) = missed {
            fill(app, conn, &id.key, gap, GapFrom::Before, MAX_CATCHUP_PAGES);
        }
        go_on(app, conn, &id.key);
        jump_if_waiting(app, conn, &id.key);
    });
}

// ── Older lines ───────────────────────────────────────────────

/// Ask the server for older lines if someone is waiting for them, or if the
/// open buffer shows lines from the local log that it has not confirmed.
pub(crate) fn go_on(app: &mut App, conn: &mut Conn, key: &str) {
    let online = remote(conn);
    let max = chathistory_max(conn);
    let conn_id = conn.id.clone();
    let open = app.active.as_ref() == Some(&conn.buf_id(key));
    let Some(b) = conn.buf_mut(key).filter(|b| b.kind != BufferKind::Server) else { return };
    if !online || b.past.server_done {
        b.past.wanted = false;
        return;
    }
    if b.past.catching_up || b.past.asking_older {
        return;
    }
    let first = oldest(b);
    let synced = b.past.synced_from;
    // Lines a jump loaded are apart from the rest: the way to them is a gap, not something to confirm.
    let apart = b.gaps.iter().filter(|g| synced.is_none_or(|t| g.before <= t)).map(|g| g.before).max();
    let unconfirmed = open && b.past.from_log && apart.or(first).is_some_and(|f| synced.is_none_or(|t| t > f));
    let before = match (unconfirmed, apart) {
        (true, _) => synced,
        // From the top of what is loaded, wherever that is.
        (false, Some(_)) => first,
        (false, None) => synced.filter(|t| *t > i64::MIN).or(first),
    };
    if !unconfirmed && !b.past.wanted {
        return;
    }
    let limit = max.min(if b.past.wanted { PAGE } else { LOG_PAGE });
    let line = match before {
        Some(t) => format!("CHATHISTORY BEFORE {} timestamp={} {limit}", b.name, iso_time(t)),
        None => format!("CHATHISTORY LATEST {} * {limit}", b.name),
    };
    let req = app.env.next_req();
    b.past.asking_older = true;
    if b.past.wanted {
        b.history = HistoryState::Loading;
    }
    app.env.emit(Effect::History { req, conn: conn_id, kind: HistoryKind::Messages, target: b.name.clone(), line });
    app.pending.insert(req, Pending::Older { buf: b.id(), before, joined: unconfirmed || apart.is_none(), limit });
}

/// `joined`: the page goes on from `synced_from`, rather than from lines a jump loaded.
pub(crate) fn older_done(app: &mut App, id: BufId, before: Option<i64>, joined: bool, limit: usize, result: Result<Reply, String>) {
    app.with_conn(&id.conn, |app, conn| {
        let now = app.now();
        let Some(b) = conn.buf_mut(&id.key) else { return };
        b.past.asking_older = false;
        if b.past.wanted {
            b.history = HistoryState::Idle;
        }
        let Ok(Reply::Messages(msgs)) = result else {
            // Scrolling on asks again.
            b.past.wanted = false;
            return settle(app, conn, &id.key);
        };
        let (start, full) = page_start(&msgs, limit, now);
        // Always a step further back, or a page of one instant would be asked for forever.
        let start = start.filter(|_| full).map_or(i64::MIN, |s| before.map_or(s, |b| s.min(b - 1)));
        if joined {
            b.past.synced_from = Some(start);
        }
        b.past.server_done = !full;
        if !b.gaps.is_empty() {
            b.gaps = add_window(&b.gaps, b.lines(), start, before.unwrap_or(i64::MAX));
        }
        let had = oldest(b);
        apply_history(app, conn, &id.key, &msgs);
        let b = conn.buf_mut(&id.key).unwrap();
        b.past.empty_pages += 1;
        if oldest(b) < had || had.is_none() || b.past.empty_pages >= MAX_EMPTY_PAGES {
            b.past.wanted = false;
        }
        settle(app, conn, &id.key);
        go_on(app, conn, &id.key);
    });
}

/// The gaps once a contiguous window of history, from `w0` to `w1`, has been
/// merged into `lines`. The window fills whatever gaps it covers; if it touches
/// no loaded line and no gap, it's an island and gets a gap to its neighbour.
pub fn add_window(gaps: &[Gap], lines: &[Line], w0: i64, w1: i64) -> Vec<Gap> {
    let mut out = Vec::new();
    let mut touches = lines.iter().any(|l| l.time >= w0 && l.time <= w1);
    for g in gaps {
        if g.before <= w0 || g.after >= w1 {
            out.push(*g);
            continue;
        }
        touches = true;
        if g.after < w0 {
            out.push(Gap { after: g.after, before: w0 });
        }
        if w1 < g.before {
            out.push(Gap { after: w1, before: g.before });
        }
    }
    if !touches {
        let prev = lines.iter().rev().find(|l| l.time < w0);
        let next = lines.iter().find(|l| l.time > w1);
        if let Some(p) = prev {
            out.push(Gap { after: p.time, before: w0 });
        }
        if let Some(n) = next {
            out.push(Gap { after: w1, before: n.time });
        }
    }
    out.sort_by_key(|g| g.after);
    out
}

/// Merge a contiguous window of history and update the buffer's gaps.
fn apply_window(app: &mut App, conn: &mut Conn, key: &str, msgs: &[IrcMessage], w0: i64, w1: i64) {
    if let Some(b) = conn.buf_mut(key) {
        b.gaps = add_window(&b.gaps, b.lines(), w0, w1);
    }
    apply_history(app, conn, key, msgs);
}

fn apply_history(app: &mut App, conn: &mut Conn, key: &str, msgs: &[IrcMessage]) {
    let lines: Vec<Line> = msgs.iter().filter_map(|m| history_line(app, conn, m)).collect();
    let reactions: Vec<(String, String, String)> = msgs
        .iter()
        .filter_map(|m| {
            let (emoji, parent) = (m.tags.get("+draft/react")?, m.tags.get("+draft/reply")?);
            let src = m.source.as_ref().filter(|s| m.command == "TAGMSG" && !app.is_ignored(conn, Some(s)))?;
            Some((parent.clone(), emoji.clone(), src.nick.clone()))
        })
        .collect();
    let Some(b) = conn.buf_mut(key) else { return };
    b.merge(lines);
    for (parent, emoji, nick) in reactions {
        b.react(&parent, &emoji, &nick);
    }
}

// ── Jumping ───────────────────────────────────────────────────

fn is_present(b: &Buffer, time: i64, msgid: &Option<String>) -> bool {
    b.lines().iter().any(|l| match (msgid, &l.msgid) {
        (Some(want), Some(have)) => want == have,
        _ => l.time == time,
    })
}

fn set_focus(app: &App, conn: &mut Conn, key: &str, time: i64, msgid: Option<String>) {
    let seq = app.env.next_seq();
    if let Some(b) = conn.buf_mut(key) {
        b.focus = Some(Focus { time, msgid, seq });
        b.touch();
    }
}

/// Scroll to a message, loading history around it first if it isn't loaded.
/// The buffer's `focus` is set when that's done.
pub(crate) fn jump_to(app: &mut App, id: &BufId, time: i64, msgid: Option<String>) {
    let key = id.key.clone();
    app.with_conn(&id.conn, |app, conn| {
        let Some(b) = conn.buf_mut(&key) else { return };
        if is_present(b, time, &msgid) {
            return set_focus(app, conn, &key, time, msgid);
        }
        // A buffer that's still loading its newest lines: let them land first,
        // so the jump knows where the gap to the present is.
        if b.pending.is_some() {
            b.jump_after_pending = Some((time, msgid));
            return;
        }
        load_around(app, conn, &key, time, msgid);
    });
}

fn continue_jump(app: &mut App, conn: &mut Conn, key: &str, time: i64, msgid: Option<String>) {
    if conn.buf(key).is_some_and(|b| is_present(b, time, &msgid)) {
        return set_focus(app, conn, key, time, msgid);
    }
    load_around(app, conn, key, time, msgid);
}

/// Load history around a message so it can be scrolled to.
fn load_around(app: &mut App, conn: &mut Conn, key: &str, time: i64, msgid: Option<String>) {
    let Some(b) = conn.buf(key) else { return };
    let (name, id) = (b.name.clone(), b.id());
    let req = app.env.next_req();
    if remote(conn) {
        // soju and others only take timestamps (MSGREFTYPES), and every hit has one.
        let by_id = msgid.as_ref().filter(|_| conn.isupport.get("MSGREFTYPES").is_some_and(|v| v.split(',').any(|t| t == "msgid")));
        let at = match by_id {
            Some(m) => format!("msgid={m}"),
            None => format!("timestamp={}", iso_time(time)),
        };
        app.env.emit(Effect::History {
            req,
            conn: conn.id.clone(),
            kind: HistoryKind::Messages,
            target: name.clone(),
            line: format!("CHATHISTORY AROUND {name} {at} 100"),
        });
        app.pending.insert(req, Pending::Around { buf: id, time, msgid, stage: AroundStage::Remote });
    } else if app.settings.store_logs {
        app.env.emit(Effect::LocalHistory { req, conn: conn.id.clone(), target: key.to_string(), before: Some(time + 1), after: None, limit: 60 });
        app.pending.insert(req, Pending::Around { buf: id, time, msgid, stage: AroundStage::LocalBefore });
    } else {
        set_focus(app, conn, key, time, msgid);
    }
}

pub(crate) fn around_done(app: &mut App, id: BufId, time: i64, msgid: Option<String>, stage: AroundStage, result: Result<Reply, String>) {
    app.with_conn(&id.conn, |app, conn| {
        let msgs = match (result, stage) {
            (Ok(Reply::Messages(m)), AroundStage::Remote) => m,
            (Ok(Reply::Messages(m)), AroundStage::LocalBefore) => {
                // The newer half is a second request.
                let req = app.env.next_req();
                app.env.emit(Effect::LocalHistory { req, conn: conn.id.clone(), target: id.key.clone(), before: None, after: Some(time), limit: 60 });
                app.pending.insert(req, Pending::Around { buf: id.clone(), time, msgid, stage: AroundStage::LocalAfter(m) });
                return;
            }
            (Ok(Reply::Messages(m)), AroundStage::LocalAfter(mut before)) => {
                before.extend(m);
                before
            }
            _ => Vec::new(),
        };
        if let (Some(first), Some(last)) = (msgs.first(), msgs.last()) {
            let now = app.now();
            apply_window(app, conn, &id.key, &msgs, msg_time(&first.tags, now), msg_time(&last.tags, now));
        }
        set_focus(app, conn, &id.key, time, msgid);
    });
}

// ── Gaps ──────────────────────────────────────────────────────

/// Whether [`fetch_gap`] can do anything right now.
pub fn can_fill(app: &App, conn: &Conn) -> bool {
    remote(conn) || app.settings.store_logs
}

/// Load a page of the lines missing in `gap`, from its older edge (`After`,
/// when scrolling down into it) or its newer one (`Before`, scrolling up).
pub(crate) fn fetch_gap(app: &mut App, conn: &mut Conn, key: &str, gap: Gap, from: GapFrom) {
    fill(app, conn, key, gap, from, 0);
}

/// [`fetch_gap`], going on by itself for up to `pages` pages.
fn fill(app: &mut App, conn: &mut Conn, key: &str, gap: Gap, from: GapFrom, pages: u32) {
    let now = app.now();
    if !can_fill(app, conn) {
        return;
    }
    let is_remote = remote(conn);
    let max = chathistory_max(conn);
    let conn_id = conn.id.clone();
    let Some(b) = conn.buf_mut(key) else { return };
    if b.filling_gap || now < b.gap_retry_at {
        return;
    }
    b.filling_gap = true;
    let req = app.env.next_req();
    let limit;
    if is_remote {
        limit = max.min(if pages > 0 { BIG_PAGE } else { 200 });
        let (a, z) = if from == GapFrom::After { (gap.after, gap.before) } else { (gap.before, gap.after) };
        let line = format!("CHATHISTORY BETWEEN {} timestamp={} timestamp={} {limit}", b.name, iso_time(a), iso_time(z));
        app.env.emit(Effect::History { req, conn: conn_id, kind: HistoryKind::Messages, target: b.name.clone(), line });
    } else {
        limit = 200;
        let (before, after) = if from == GapFrom::After { (None, Some(gap.after)) } else { (Some(gap.before), None) };
        app.env.emit(Effect::LocalHistory { req, conn: conn_id, target: key.to_string(), before, after, limit });
    }
    let id = b.id();
    app.pending.insert(req, Pending::Gap { buf: id, gap, from, remote: is_remote, limit, pages });
}

/// A page of a gap has arrived; `source` is whether it came from the server, and the limit it was asked with.
pub(crate) fn gap_done(app: &mut App, id: BufId, gap: Gap, from: GapFrom, source: (bool, usize), pages: u32, result: Result<Reply, String>) {
    let (is_remote, limit) = source;
    app.with_conn(&id.conn, |app, conn| {
        let now = app.now();
        let Some(b) = conn.buf_mut(&id.key) else { return };
        b.filling_gap = false;
        let Ok(Reply::Messages(raw)) = result else {
            b.gap_retry_at = now + 5000;
            return;
        };
        let (msgs, done): (Vec<IrcMessage>, bool) = if is_remote {
            let done = !page_start(&raw, limit, now).1;
            (raw, done)
        } else {
            let total = raw.len();
            let kept: Vec<IrcMessage> = raw
                .into_iter()
                .filter(|m| {
                    let t = msg_time(&m.tags, now);
                    t > gap.after && t < gap.before
                })
                .collect();
            let done = total < limit || kept.len() < total;
            (kept, done)
        };
        let (mut w0, mut w1) = (gap.after, gap.before);
        // A page that doesn't move past the edge (all on one timestamp) would
        // be fetched again forever; treat it as the whole gap.
        if !done {
            if let (Some(first), Some(last)) = (msgs.first(), msgs.last()) {
                match from {
                    GapFrom::After => w1 = msg_time(&last.tags, now).max(gap.after + 1),
                    GapFrom::Before => w0 = msg_time(&first.tags, now).min(gap.before - 1),
                }
            }
        }
        apply_window(app, conn, &id.key, &msgs, w0, w1);
        let rest = Gap { after: gap.after, before: w0 };
        if pages > 1 && from == GapFrom::Before && conn.buf(&id.key).is_some_and(|b| b.gaps.contains(&rest)) {
            fill(app, conn, &id.key, rest, from, pages - 1);
        }
    });
}

/// Open query buffers for recent conversations the server remembers.
pub(crate) fn fetch_targets(app: &mut App, conn: &mut Conn) {
    if !conn.has("draft/chathistory") || conn.is_control() {
        return;
    }
    let now = app.now();
    let line = format!("CHATHISTORY TARGETS timestamp={} timestamp={} 50", iso_time(now + 60_000), iso_time(now - 14 * 86_400_000));
    let req = app.env.next_req();
    app.env.emit(Effect::History { req, conn: conn.id.clone(), kind: HistoryKind::Targets, target: "*".into(), line });
    app.pending.insert(req, Pending::Targets { conn: conn.id.clone() });
}

pub(crate) fn targets_done(app: &mut App, conn_id: &str, result: Result<Reply, String>) {
    app.with_conn(conn_id, |_, conn| {
        let Ok(Reply::Messages(msgs)) = result else {
            // Not knowing which conversations went on, ask about each.
            let open: Vec<String> = conn.buffers_iter().filter(|b| b.kind == BufferKind::Query).map(|b| b.key()).collect();
            return open.iter().for_each(|key| queue_catch_up(conn, key));
        };
        for m in msgs {
            let target = m.param(1);
            if target.is_empty() || conn.is_channel(target) || conn.is_me(target) {
                continue;
            }
            let key = conn.ensure(target, Some(BufferKind::Query));
            // When its newest message was sent: nothing to fetch if that is one we have.
            let last = crate::irc::parse_time(m.param(2));
            let have = conn.buf(&key).and_then(newest);
            if have.is_none() || last.is_none_or(|t| Some(t) > have) {
                queue_catch_up(conn, &key);
            }
        }
    });
    flush_catch_ups(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::LineType;

    const BASE: i64 = 1_767_225_600_000; // 2026-01-01T00:00:00Z
    fn t(s: i64) -> i64 {
        BASE + s * 1000
    }
    fn line(id: u64, s: i64) -> Line {
        Line::new(id, t(s), LineType::Privmsg, "ann", format!("t{s}"))
    }

    #[test]
    fn add_window_leaves_a_gap_between_an_old_window_and_the_present() {
        let lines = [line(1, 100), line(2, 101), line(3, 102)];
        assert_eq!(add_window(&[], &lines, t(10), t(20)), vec![Gap { after: t(20), before: t(100) }]);
        assert_eq!(add_window(&[], &lines, t(50), t(101)), vec![]);
    }

    #[test]
    fn add_window_shrinks_or_splits_the_gaps_it_covers() {
        let lines = [line(1, 100), line(2, 101), line(3, 102)];
        let gap = [Gap { after: t(20), before: t(100) }];
        assert_eq!(add_window(&gap, &lines, t(20), t(40)), vec![Gap { after: t(40), before: t(100) }]);
        assert_eq!(add_window(&gap, &lines, t(60), t(100)), vec![Gap { after: t(20), before: t(60) }]);
        assert_eq!(add_window(&gap, &lines, t(40), t(60)), vec![Gap { after: t(20), before: t(40) }, Gap { after: t(60), before: t(100) }]);
        assert_eq!(add_window(&gap, &lines, t(20), t(100)), vec![]);
    }

    #[test]
    fn merge_skips_known_lines_and_near_duplicates() {
        let mut a = line(1, 10);
        a.msgid = Some("m1".into());
        let loose = line(2, 20);
        let existing = vec![a.clone(), loose.clone()];
        assert!(merge_lines(&existing, vec![a.clone()]).is_none());
        // Same content a second apart, no msgid: the logged copy of our own line.
        let mut dup = loose.clone();
        dup.id = 9;
        dup.time += 1000;
        assert!(merge_lines(&existing, vec![dup]).is_none());
        let mut newer = line(3, 5);
        newer.text = "other".into();
        let merged = merge_lines(&existing, vec![newer]).unwrap();
        assert_eq!(merged.iter().map(|l| l.id).collect::<Vec<_>>(), vec![3, 1, 2]);
    }
}
