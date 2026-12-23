//! A buffer: one channel, conversation, or a connection's server log.

use crate::composer::Composer;
use crate::effect::ReqId;
use crate::env::Env;
use crate::history::{merge_lines, Past};
use crate::irc::{Fold, PrefixMap};
use crate::types::{Line, LineType, NotifyLevel};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

/// Rows are windowed by the UI, so the cap is about memory and the O(n)
/// derivations per new line (unread counts, timeline).
pub const MAX_LINES: usize = 20_000;
/// Trimmed in chunks so a busy channel doesn't shift the array on every line.
pub const TRIM_TO: usize = 18_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BufferKind {
    Server,
    Channel,
    Query,
}

/// Names a buffer within the app: its connection and its folded name
/// (empty for the connection's server buffer). Renaming a buffer changes it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BufId {
    pub conn: String,
    pub key: String,
}

impl BufId {
    pub fn new(conn: impl Into<String>, key: impl Into<String>) -> BufId {
        BufId { conn: conn.into(), key: key.into() }
    }

    pub fn server(conn: impl Into<String>) -> BufId {
        BufId { conn: conn.into(), key: String::new() }
    }

    pub fn is_server(&self) -> bool {
        self.key.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Member {
    pub nick: String,
    /// Prefix symbols, highest rank first (`@+`).
    pub prefix: String,
    pub away: bool,
    pub account: Option<String>,
    pub user: Option<String>,
    pub host: Option<String>,
    pub realname: Option<String>,
}

impl Member {
    pub fn new(nick: impl Into<String>) -> Member {
        Member { nick: nick.into(), ..Member::default() }
    }

    /// The highest-ranked prefix symbol, if any.
    pub fn top_prefix(&self) -> Option<char> {
        self.prefix.chars().next()
    }
}

/// One entry of a channel list mode: a ban, exception, invite exception or quiet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub mask: String,
    pub set_by: String,
    /// When it was set (ms), or 0 if the server did not say.
    pub set_at: i64,
}

/// An unloaded stretch between loaded lines: lines newer than `after` and
/// older than `before` may be missing. Both are times of loaded lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub after: i64,
    pub before: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryState {
    #[default]
    Idle,
    Loading,
    Done,
}

/// A line to scroll to and flash, set by search results and reply quotes.
/// `seq` changes on every request, so asking for the same line twice works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focus {
    pub time: i64,
    pub msgid: Option<String>,
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub unread: usize,
    pub highlights: usize,
    /// Highlights counting every message, for buffers notifying on all.
    pub all: usize,
}

/// Locale-ish ordering for names: punctuation, then digits, then letters.
pub(crate) fn collate(a: &str, b: &str) -> Ordering {
    fn key(c: char) -> (u8, char) {
        if c.is_alphabetic() {
            (2, c)
        } else if c.is_numeric() {
            (1, c)
        } else {
            (0, c)
        }
    }
    a.chars().map(key).cmp(b.chars().map(key))
}

/// Where each msgid is in `lines`, kept up as lines arrive at the end.
#[derive(Default)]
struct MsgidIndex {
    /// False until built, and after lines moved (history merged, a late line slotted in).
    valid: bool,
    /// Lines trimmed off the front since the positions were recorded.
    base: usize,
    at: HashMap<String, usize>,
    builds: u32,
}

/// The order of `members` by rank then name, as positions in the map.
struct SortedMembers {
    rev: u64,
    symbols: String,
    order: Vec<u32>,
}

pub struct Buffer {
    pub(crate) env: Env,
    pub conn_id: String,
    /// The connection's stable preference key (`serverId|netid`).
    pub(crate) conn_pref: String,
    pub kind: BufferKind,
    pub name: String,
    pub(crate) fold: Fold,
    lines: Vec<Line>,
    members: BTreeMap<String, Member>,
    pub topic: String,
    pub topic_by: String,
    pub topic_time: i64,
    /// The channel's settings as a mode string (`+ntk key`), kept from 324 and MODE.
    pub modes: String,
    /// The same, as letters with their arguments, in the order set. List modes
    /// (bans and the like) are in `lists`, member prefixes on the members.
    mode_set: Vec<(char, Option<String>)>,
    /// List modes (`b`, `e`, `I`, `q`…) as last fetched, kept up by MODE changes.
    pub lists: BTreeMap<char, Vec<ListEntry>>,
    /// List replies being collected, by mode letter.
    pub(crate) list_acc: BTreeMap<char, Vec<ListEntry>>,
    pub joined: bool,
    pub read_marker: i64,
    /// Where the "New" divider goes; 0 for none. Set when the buffer is opened.
    pub divider: i64,
    pub history: HistoryState,
    /// Unloaded stretches between loaded lines, oldest first.
    pub gaps: Vec<Gap>,
    /// Nick → when the typing indicator lapses (ms).
    pub typing: BTreeMap<String, i64>,
    /// The message the composer is replying to.
    pub reply_to: Option<Line>,
    pub focus: Option<Focus>,
    pub want_joined: bool,
    /// Channel key, remembered for rejoining.
    pub join_key: String,
    pub composer: Composer,
    pub(crate) names_acc: Option<BTreeMap<String, Member>>,
    /// The saved draft has been put in the composer (on first open), so the composer is now the truth.
    pub(crate) draft_restored: bool,
    /// Marked unread by hand while open: seeing it doesn't mark it read until it is left.
    pub(crate) hold_unread: bool,
    /// How far back the lines go, and where they came from.
    pub(crate) past: Past,
    /// Restored from last time and not rejoined yet, though we are about to.
    pub(crate) rejoining: bool,
    /// We just joined: the modes and the members' details have yet to be asked for.
    pub(crate) details_due: bool,
    /// The NAMES that follows a join is still arriving.
    pub(crate) naming: bool,
    pub(crate) last_typing_sent: i64,
    /// The latest-lines request in flight, if any.
    pub(crate) pending: Option<ReqId>,
    pub(crate) filling_gap: bool,
    pub(crate) gap_retry_at: i64,
    /// A jump waiting for the in-flight history request to land.
    pub(crate) jump_after_pending: Option<(i64, Option<String>)>,
    rev: u64,
    lines_rev: u64,
    members_rev: u64,
    counts: Cell<Option<(u64, i64, Counts)>>,
    msgid_index: RefCell<MsgidIndex>,
    sorted: RefCell<Option<SortedMembers>>,
    sorts: Cell<u32>,
}

impl Buffer {
    pub(crate) fn new(env: &Env, conn_id: &str, conn_pref: &str, fold: Fold, has_read_marker: bool, kind: BufferKind, name: &str) -> Buffer {
        Buffer {
            env: env.clone(),
            conn_id: conn_id.into(),
            conn_pref: conn_pref.into(),
            kind,
            name: name.into(),
            fold,
            lines: Vec::new(),
            members: BTreeMap::new(),
            topic: String::new(),
            topic_by: String::new(),
            topic_time: 0,
            modes: String::new(),
            mode_set: Vec::new(),
            lists: BTreeMap::new(),
            list_acc: BTreeMap::new(),
            joined: false,
            // Without server-side markers everything already here counts as read.
            read_marker: if has_read_marker { 0 } else { env.now() },
            divider: 0,
            history: HistoryState::Idle,
            gaps: Vec::new(),
            typing: BTreeMap::new(),
            reply_to: None,
            focus: None,
            want_joined: false,
            join_key: String::new(),
            composer: Composer::default(),
            names_acc: None,
            draft_restored: false,
            hold_unread: false,
            past: Past::default(),
            rejoining: false,
            details_due: false,
            naming: false,
            last_typing_sent: 0,
            pending: None,
            filling_gap: false,
            gap_retry_at: 0,
            jump_after_pending: None,
            rev: 1,
            lines_rev: 1,
            members_rev: 1,
            counts: Cell::new(None),
            msgid_index: RefCell::new(MsgidIndex::default()),
            sorted: RefCell::new(None),
            sorts: Cell::new(0),
        }
    }

    /// Folded name; empty for the server buffer.
    pub fn key(&self) -> String {
        if self.kind == BufferKind::Server {
            String::new()
        } else {
            self.fold.apply(&self.name)
        }
    }

    pub fn id(&self) -> BufId {
        BufId { conn: self.conn_id.clone(), key: self.key() }
    }

    /// Stable across restarts; used for saved preferences.
    pub fn pref_key(&self) -> String {
        format!("{}|{}", self.conn_pref, self.key())
    }

    /// Bumps whenever anything about the buffer changes; the UI compares it
    /// to know whether to rebuild this buffer's view.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Bumps when the set of lines (or a line's content) changes, so a
    /// message list can reuse its layout while only members or topic moved.
    pub fn lines_rev(&self) -> u64 {
        self.lines_rev
    }

    /// Bumps when who is here changes, or a member's prefix, away state or account.
    pub fn members_rev(&self) -> u64 {
        self.members_rev
    }

    pub(crate) fn touch(&mut self) {
        self.rev += 1;
        self.env.touch();
    }

    /// The draft changed and nothing else: see [`Env::touch_draft`].
    pub(crate) fn touch_draft(&mut self) {
        self.rev += 1;
        self.env.touch_draft();
    }

    fn touch_members(&mut self) {
        self.members_rev += 1;
        self.touch();
    }

    fn touch_lines(&mut self) {
        self.lines_rev += 1;
        self.touch();
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    pub fn last_line(&self) -> Option<&Line> {
        self.lines.last()
    }

    /// Replaces every line (tests, `/clear`).
    pub fn set_lines(&mut self, lines: Vec<Line>) {
        self.lines = lines;
        self.msgid_index.get_mut().valid = false;
        self.touch_lines();
    }

    pub fn clear(&mut self) {
        self.set_lines(Vec::new());
        self.gaps.clear();
        self.past = Past::default();
    }

    pub(crate) fn set_fold(&mut self, fold: Fold) {
        if self.fold == fold {
            return;
        }
        self.fold = fold;
        // Members are filed under their folded nick.
        self.members = std::mem::take(&mut self.members).into_values().map(|m| (fold.apply(&m.nick), m)).collect();
        self.members_rev += 1;
    }

    pub fn find_msgid(&self, msgid: &str) -> Option<&Line> {
        let mut idx = self.msgid_index.borrow_mut();
        if !idx.valid {
            idx.at.clear();
            for (i, l) in self.lines.iter().enumerate() {
                if let Some(m) = &l.msgid {
                    idx.at.insert(m.clone(), i);
                }
            }
            idx.base = 0;
            idx.valid = true;
            idx.builds += 1;
        }
        idx.at.get(msgid).and_then(|i| self.lines.get(*i - idx.base))
    }

    /// How often the msgid index was built from scratch (tests).
    pub fn msgid_index_builds(&self) -> u32 {
        self.msgid_index.borrow().builds
    }

    pub fn line_by_id(&self, id: u64) -> Option<&Line> {
        self.lines.iter().rev().find(|l| l.id == id)
    }

    /// Unread messages from others after the read marker.
    pub fn unread(&self) -> usize {
        self.counts().unread
    }

    /// Mentions waiting (every message, in a query or when notifying on all).
    pub fn highlights(&self, level: Option<NotifyLevel>) -> usize {
        if level == Some(NotifyLevel::None) {
            return 0;
        }
        let c = self.counts();
        if self.kind == BufferKind::Query || level == Some(NotifyLevel::All) {
            c.all
        } else {
            c.highlights
        }
    }

    fn counts(&self) -> Counts {
        if let Some((rev, marker, c)) = self.counts.get() {
            if rev == self.lines_rev && marker == self.read_marker {
                return c;
            }
        }
        let c = Counts {
            unread: crate::unread::count_unread(&self.lines, self.read_marker),
            highlights: crate::unread::count_highlights(&self.lines, self.read_marker, false),
            all: crate::unread::count_highlights(&self.lines, self.read_marker, true),
        };
        self.counts.set(Some((self.lines_rev, self.read_marker, c)));
        c
    }

    /// Replace the channel modes (324).
    pub(crate) fn reset_modes(&mut self, modes: Vec<(char, Option<String>)>) {
        self.mode_set = modes;
        self.render_modes();
    }

    /// Apply one parameter or flag mode change (MODE).
    pub(crate) fn apply_mode(&mut self, adding: bool, ch: char, arg: Option<String>) {
        match (adding, self.mode_set.iter_mut().find(|(c, _)| *c == ch)) {
            (true, Some(slot)) => slot.1 = arg,
            (true, None) => self.mode_set.push((ch, arg)),
            (false, _) => self.mode_set.retain(|(c, _)| *c != ch),
        }
        self.render_modes();
    }

    /// Whether the channel has mode `ch` set, and its argument.
    pub fn mode(&self, ch: char) -> Option<Option<&str>> {
        self.mode_set.iter().find(|(c, _)| *c == ch).map(|(_, a)| a.as_deref())
    }

    fn render_modes(&mut self) {
        let letters: String = self.mode_set.iter().map(|(c, _)| *c).collect();
        let args = self.mode_set.iter().filter_map(|(_, a)| a.as_deref());
        self.modes =
            if letters.is_empty() { String::new() } else { std::iter::once(format!("+{letters}")).chain(args.map(String::from)).collect::<Vec<_>>().join(" ") };
        self.touch();
    }

    pub fn set_read_marker(&mut self, t: i64) {
        if self.read_marker != t {
            self.read_marker = t;
            self.touch();
        }
    }

    pub fn push(&mut self, mut line: Line) {
        self.stamp_prefix(&mut line);
        // Live lines are almost always newest; keep order if a server-time tag says otherwise.
        let at = match self.lines.last() {
            Some(last) if last.time > line.time => self.lines.partition_point(|l| l.time <= line.time),
            _ => self.lines.len(),
        };
        let idx = self.msgid_index.get_mut();
        if idx.valid {
            if at < self.lines.len() {
                // Every later line moves.
                idx.valid = false;
            } else if let Some(m) = &line.msgid {
                idx.at.insert(m.clone(), idx.base + at);
            }
        }
        self.lines.insert(at, line);
        if self.lines.len() > MAX_LINES {
            let cut = self.lines.len() - TRIM_TO;
            self.lines.drain(..cut);
            if idx.valid {
                idx.base += cut;
                let base = idx.base;
                idx.at.retain(|_, i| *i >= base);
            }
            self.history = HistoryState::Idle;
            // Paging back from the new oldest line covers a gap that was cut off.
            if let Some(first) = self.lines.first().map(|l| l.time) {
                self.gaps.retain(|g| g.after >= first);
                self.past.forget_before(first);
            }
        }
        self.touch_lines();
    }

    /// Add lines from history, skipping ones already present.
    pub fn merge(&mut self, mut incoming: Vec<Line>) {
        for l in &mut incoming {
            self.stamp_prefix(l);
        }
        if let Some(next) = merge_lines(&self.lines, incoming) {
            self.lines = next;
            self.msgid_index.get_mut().valid = false;
            self.touch_lines();
        }
    }

    /// Record a +draft/react on the message with `msgid`.
    pub fn react(&mut self, msgid: &str, emoji: &str, nick: &str) {
        let fold = self.fold;
        let Some(l) = self.lines.iter_mut().find(|l| l.msgid.as_deref() == Some(msgid)) else { return };
        match l.reactions.iter_mut().find(|(e, _)| e == emoji) {
            Some((_, who)) => {
                if who.iter().any(|n| fold.apply(n) == fold.apply(nick)) {
                    return;
                }
                who.push(nick.to_string());
            }
            None => l.reactions.push((emoji.to_string(), vec![nick.to_string()])),
        }
        self.touch_lines();
    }

    /// Mark a message deleted (draft/message-redaction).
    pub fn redact(&mut self, msgid: &str) {
        let mut changed = false;
        for l in self.lines.iter_mut().filter(|l| l.msgid.as_deref() == Some(msgid)) {
            l.redacted = true;
            l.reactions.clear();
            changed = true;
        }
        if changed {
            self.touch_lines();
        }
    }

    /// Stamped on the line rather than looked up when rendering, so rows don't
    /// change on every join and mode change. History gets the current prefix.
    fn stamp_prefix(&self, l: &mut Line) {
        if self.kind != BufferKind::Channel || l.prefix.is_some() || l.nick.is_empty() {
            return;
        }
        if !matches!(l.kind, LineType::Privmsg | LineType::Action | LineType::Notice) {
            return;
        }
        if let Some(p) = self.member(&l.nick).and_then(|m| m.top_prefix()) {
            l.prefix = Some(p.to_string());
        }
    }

    pub fn member(&self, nick: &str) -> Option<&Member> {
        self.members.get(&self.fold.apply(nick))
    }

    pub fn set_member(&mut self, m: Member) {
        let key = self.fold.apply(&m.nick);
        if self.members.get(&key) == Some(&m) {
            return self.touch();
        }
        self.members.insert(key, m);
        self.touch_members();
    }

    /// Replace everyone (the end of a NAMES reply). Keys are folded nicks.
    pub(crate) fn set_members(&mut self, members: BTreeMap<String, Member>) {
        self.members = members;
        self.touch_members();
    }

    /// Give lines loaded before anyone was known to be here their senders' prefixes.
    pub(crate) fn stamp_prefixes(&mut self) {
        let mut lines = std::mem::take(&mut self.lines);
        let mut changed = false;
        for l in lines.iter_mut().filter(|l| l.prefix.is_none()) {
            self.stamp_prefix(l);
            changed |= l.prefix.is_some();
        }
        self.lines = lines;
        if changed {
            self.touch_lines();
        }
    }

    /// In the channel, or about to be again after a restart.
    pub fn is_in(&self) -> bool {
        self.joined || self.rejoining
    }

    pub fn remove_member(&mut self, nick: &str) -> bool {
        let had = self.members.remove(&self.fold.apply(nick)).is_some();
        if had {
            self.touch_members();
        }
        had
    }

    pub fn clear_members(&mut self) {
        if !self.members.is_empty() {
            self.members.clear();
            self.touch_members();
        }
    }

    pub fn member_count(&self) -> usize {
        self.members.len()
    }

    /// Members unordered.
    pub fn members(&self) -> impl Iterator<Item = &Member> {
        self.members.values()
    }

    /// Members by rank, then name.
    /// The order is kept until the members or the server's prefixes change.
    pub fn sorted_members(&self, prefix: &PrefixMap) -> Vec<&Member> {
        let mut cache = self.sorted.borrow_mut();
        if !cache.as_ref().is_some_and(|c| c.rev == self.members_rev && c.symbols == prefix.symbols) {
            let unranked = prefix.symbols.chars().count();
            // The map's keys are the folded nicks, so comparing them allocates nothing.
            let mut keyed: Vec<(usize, &str, u32)> = self
                .members
                .iter()
                .enumerate()
                .map(|(i, (key, m))| (m.top_prefix().and_then(|c| prefix.rank(c)).unwrap_or(unranked), key.as_str(), i as u32))
                .collect();
            keyed.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| collate(a.1, b.1)));
            *cache = Some(SortedMembers { rev: self.members_rev, symbols: prefix.symbols.clone(), order: keyed.into_iter().map(|k| k.2).collect() });
            self.sorts.set(self.sorts.get() + 1);
        }
        let all: Vec<&Member> = self.members.values().collect();
        cache.as_ref().map(|c| c.order.iter().map(|&i| all[i as usize]).collect()).unwrap_or_default()
    }

    /// How often the members were sorted (tests).
    pub fn member_sorts(&self) -> u32 {
        self.sorts.get()
    }
}
