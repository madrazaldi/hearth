//! One IRC connection as an actor: it owns the socket, negotiates
//! capabilities and SASL, keeps the link alive, reconnects with backoff, and
//! forwards everything it reads to the app.

use super::events::{Emitter, Event, Status};
use super::manager::{child_id, Manager};
use super::message::{casefold, unescape_tag, Message, Source};
use super::scram::{Hash, Scram};
use super::time::{format_ms, now_ms, parse_ms};
use super::transport::{self, Endpoint, LineWriter};
use crate::config::{SaslMechanism, ServerConfig};
use crate::store::{Db, LogEntry, SessionInfo};
use anyhow::{anyhow, Result};
use base64::Engine;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const WANTED_CAPS: &[&str] = &[
    "account-notify",
    "account-tag",
    "away-notify",
    "batch",
    "cap-notify",
    "chghost",
    "draft/account-registration",
    "draft/channel-rename",
    "draft/chathistory",
    "draft/event-playback",
    "draft/extended-monitor",
    "draft/message-redaction",
    "draft/metadata-2",
    "draft/multiline",
    "draft/pre-away",
    "draft/read-marker",
    "echo-message",
    "extended-join",
    "extended-monitor",
    "invite-notify",
    "labeled-response",
    "message-tags",
    "multi-prefix",
    "server-time",
    "setname",
    "soju.im/bouncer-networks",
    "soju.im/search",
    "standard-replies",
    "userhost-in-names",
    "znc.in/batch",
    "znc.in/playback",
    "znc.in/self-message",
];

/// Metadata keys the UI shows (draft/metadata-2).
const METADATA_KEYS: &str = "avatar display-name";

/// A registered link is pinged this often, which also measures its lag.
const PING_EVERY: Duration = Duration::from_secs(30);

/// A link that stays silent this long after a PING is dead.
const PING_TIMEOUT: Duration = Duration::from_secs(20);

/// What our own PINGs carry, to tell their PONGs from any other.
const PING_TOKEN: &str = "hearth";

/// Lines accepted in one incoming multiline batch before the rest is dropped.
const MAX_MULTILINE_LINES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryKind {
    Messages,
    Targets,
    Search,
}

/// The names the app's command layer uses; anything else is a plain
/// CHATHISTORY request.
impl From<&str> for HistoryKind {
    fn from(kind: &str) -> Self {
        match kind {
            "targets" => HistoryKind::Targets,
            "search" => HistoryKind::Search,
            _ => HistoryKind::Messages,
        }
    }
}

impl HistoryKind {
    fn batch_type(self) -> &'static str {
        match self {
            HistoryKind::Messages => "chathistory",
            HistoryKind::Targets => "draft/chathistory-targets",
            HistoryKind::Search => "soju.im/search",
        }
    }

    fn cap(self) -> &'static str {
        match self {
            HistoryKind::Search => "soju.im/search",
            _ => "draft/chathistory",
        }
    }
}

type Reply = oneshot::Sender<Result<Vec<Message>, String>>;

pub enum Cmd {
    Send(Vec<String>),
    History { kind: HistoryKind, target: String, line: String, reply: Reply },
    Quit(Option<String>),
    Reconnect,
}

pub struct Spec {
    pub id: String,
    pub server: ServerConfig,
    /// soju network id to bind to (child connections of a bouncer).
    pub bind: Option<String>,
    /// Distinguishes this actor from a later one reusing the same id.
    pub generation: u64,
    pub db: Arc<Db>,
    /// Lines queued for the socket but not yet written.
    pub backlog: Arc<AtomicUsize>,
    /// Stretch each retry wait by a random amount (see [`backoff`]). Off in
    /// tests that count the seconds.
    pub jitter: bool,
}

enum End {
    Quit,
    Reconnect,
    Error(anyhow::Error, bool),
    /// Retrying cannot help, so the actor waits to be told to reconnect.
    Fatal(String),
    /// The server's STS policy asks us to reconnect over TLS on this port.
    Upgrade(u16),
    /// The bouncer network this connection is for does not exist.
    Gone,
}

/// What an actor remembers from one session to the next.
#[derive(Default)]
struct Carry {
    /// The away message the user last set, restored with draft/pre-away.
    away: Option<String>,
    /// When (ms) the newest message this actor has seen was sent, so ZNC is
    /// asked to play back only what came after it.
    last_seen: i64,
}

impl Carry {
    /// Follow the user's AWAY commands, sent or not.
    fn note(&mut self, line: &str) {
        if let Some(m) = Message::parse(line).filter(|m| m.command == "AWAY") {
            self.away = Some(m.param(0).to_string()).filter(|reason| !reason.is_empty());
        }
    }
}

pub async fn run(spec: Spec, mut rx: mpsc::UnboundedReceiver<Cmd>, emitter: Emitter, manager: Weak<Manager>) {
    let mut carry = Carry::default();
    let mut attempt: u32 = 0;
    let mut upgrade: Option<u16> = None;
    // Commands that arrive while the link is still being made; the session
    // handles them once it is up, or they are settled here if it never is.
    let mut early: Vec<Cmd> = Vec::new();
    // The networks a bouncer had last time connect along with it, rather than after it has listed them again.
    if let (None, Some(m)) = (&spec.bind, manager.upgrade()) {
        for netid in spec.db.known_networks(&spec.server.id) {
            m.ensure_child(&spec.server, &netid);
        }
    }
    loop {
        emitter.emit(Event::Status { conn: spec.id.clone(), status: Status::Connecting, error: None, retry_in: None });
        let mut retry = true;
        let error = match session(&spec, upgrade, &mut rx, &mut early, &mut carry, &emitter, &manager).await {
            End::Quit => break,
            End::Gone => {
                log::info!("{}: the bouncer does not have this network", spec.id);
                spec.db.forget_network(&spec.id);
                break;
            }
            End::Reconnect => {
                attempt = 0;
                None
            }
            End::Upgrade(port) => {
                log::info!("{}: STS policy requires TLS, reconnecting on port {port}", spec.id);
                upgrade = Some(port);
                attempt = 0;
                None
            }
            End::Error(e, was_registered) => {
                if was_registered {
                    attempt = 0;
                }
                Some(format!("{e:#}"))
            }
            End::Fatal(reason) => {
                attempt = 0;
                retry = false;
                Some(reason)
            }
        };

        attempt = attempt.saturating_add(1);
        // None waits for a command instead of the clock.
        let delay = match &error {
            None => Some(Duration::ZERO),
            Some(_) if retry => Some(backoff(attempt, if spec.jitter { random_unit() } else { 0.0 })),
            Some(_) => None,
        };
        let retry_in = delay.filter(|_| error.is_some()).map(|d| d.as_millis().div_ceil(1000) as u64);
        emitter.emit(Event::Status { conn: spec.id.clone(), status: Status::Disconnected, error: error.clone(), retry_in });

        // What arrived while the session was ending cuts the wait short.
        let mut reconnect = false;
        let mut quit = false;
        for cmd in early.drain(..) {
            match cmd {
                Cmd::Quit(_) => quit = true,
                Cmd::Reconnect => reconnect = true,
                Cmd::History { reply, .. } => {
                    let _ = reply.send(Err("not connected".into()));
                }
                Cmd::Send(lines) => lines.iter().for_each(|l| carry.note(l)),
            }
        }
        if quit {
            break;
        }
        if reconnect {
            continue;
        }

        let sleep = async {
            match delay {
                Some(wait) => tokio::time::sleep(wait).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(sleep);
        let quit = loop {
            tokio::select! {
                _ = &mut sleep => break false,
                cmd = rx.recv() => match cmd {
                    None | Some(Cmd::Quit(_)) => break true,
                    Some(Cmd::Reconnect) => break false,
                    Some(Cmd::History { reply, .. }) => { let _ = reply.send(Err("not connected".into())); }
                    Some(Cmd::Send(lines)) => lines.iter().for_each(|l| carry.note(l)),
                },
            }
        };
        if quit {
            break;
        }
    }
    if let Some(m) = manager.upgrade() {
        m.actor_finished(&spec.id, spec.generation);
    }
}

/// Backoff after `attempt` consecutive failures: 2s, 4s, ... capped at two minutes.
pub fn backoff_secs(attempt: u32) -> u64 {
    2u64.pow(attempt.min(7)).min(120)
}

/// The wait before retry number `attempt`: the backoff, stretched by up to a
/// quarter (`spread` runs from 0 to 1). Connections that dropped together,
/// such as a bouncer's networks, then don't all come back in the same instant.
pub fn backoff(attempt: u32, spread: f64) -> Duration {
    let base = backoff_secs(attempt) * 1000;
    Duration::from_millis(base + (base as f64 * 0.25 * spread.clamp(0.0, 1.0)) as u64)
}

/// A random number from 0 to 1.
fn random_unit() -> f64 {
    let mut bytes = [0u8; 2];
    match getrandom::fill(&mut bytes) {
        Ok(()) => f64::from(u16::from_le_bytes(bytes)) / f64::from(u16::MAX),
        Err(_) => 0.5,
    }
}

struct Pending {
    id: u64,
    kind: HistoryKind,
    /// Case-folded target, for matching unlabeled replies.
    target: String,
    label: Option<String>,
    /// A reply batch has been matched to this request.
    assigned: bool,
    messages: Vec<Message>,
    reply: Reply,
}

/// Where the contents of a batch go.
#[derive(Debug, Clone)]
enum Route {
    /// Collected as the reply to a pending request.
    Collect(u64),
    /// A batch nested inside a collected one (e.g. multiline): its messages
    /// belong to the same reply, but its end doesn't complete it.
    Nested(u64),
    /// A labeled-response wrapper around the reply to a pending request.
    Wrap(u64),
    /// A labeled response to a line the app sent; its messages carry
    /// this label so the UI can route them.
    Label(String),
    Other,
}

/// A draft/multiline batch being collected, sent or received.
struct Multiline {
    open: Message,
    parts: Vec<Message>,
}

impl Multiline {
    /// The batch as one PRIVMSG/NOTICE with newline-separated text. It keeps
    /// the opening line's tags (msgid, time, label, and the parent batch), so
    /// it's routed exactly as a single message would be.
    fn combine(self) -> Option<Message> {
        let first = self.parts.first()?;
        let mut text = String::new();
        for (i, p) in self.parts.iter().enumerate() {
            if i > 0 && p.tag("draft/multiline-concat").is_none() {
                text.push('\n');
            }
            text.push_str(p.param(1));
        }
        let mut tags = self.open.tags.clone();
        for (k, v) in &first.tags {
            if k != "batch" && k != "draft/multiline-concat" {
                tags.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        let target = match self.open.param(2) {
            "" => first.param(0).to_string(),
            t => t.to_string(),
        };
        Some(Message { tags, source: self.open.source.clone().or_else(|| first.source.clone()), command: first.command.clone(), params: vec![target, text] })
    }
}

enum Sasl {
    Plain,
    External,
    Scram(Box<Scram>),
    /// SCRAM, while its key is derived on another thread.
    Deriving(Hash),
}

/// A SCRAM exchange coming back from key derivation with its answer.
type Derived = (Box<Scram>, Result<String, String>);

struct State<'a> {
    spec: &'a Spec,
    carry: &'a mut Carry,
    emitter: &'a Emitter,
    manager: &'a Weak<Manager>,
    out: mpsc::UnboundedSender<String>,
    /// Whether this link is encrypted, and the port it uses (for STS).
    secure: bool,
    port: u16,
    nick: String,
    registered: bool,
    welcomed: bool,
    available: BTreeMap<String, String>,
    enabled: BTreeSet<String>,
    ls_buffer: Vec<String>,
    reqs_outstanding: usize,
    cap_ended: bool,
    isupport: BTreeMap<String, String>,
    batches: HashMap<String, Route>,
    /// Incoming and outgoing draft/multiline batches, by reference.
    multiline: HashMap<String, Multiline>,
    sent_multiline: HashMap<String, Multiline>,
    pending: Vec<Pending>,
    next_id: u64,
    sasl: Option<Sasl>,
    sasl_step: u8,
    sasl_in: String,
    sasl_fell_back: bool,
    sasl_ok: bool,
    /// Why SASL failed, in the server's words.
    sasl_error: Option<String>,
    /// Set when the session must end and not be retried.
    fatal: Option<String>,
    sts_upgrade: Option<u16>,
    /// The user sent QUIT themselves: the link closing is expected.
    user_quit: bool,
    urgent: mpsc::UnboundedSender<String>,
    derived: mpsc::UnboundedSender<Derived>,
    /// When the last keepalive PING went out, and whether its PONG is due.
    ping_at: Instant,
    ping_open: bool,
    /// Registration lines waiting for the server's capability list.
    held: Vec<String>,
    /// Lines from the app that wait until we are registered.
    unsent: Vec<String>,
    /// The networks listed so far in the bouncer's opening batch, and its reference.
    listing: Option<(String, HashSet<String>)>,
    /// The bouncer network we were to bind to does not exist.
    gone: bool,
}

impl State<'_> {
    fn send(&self, line: impl Into<String>) {
        self.spec.backlog.fetch_add(1, Ordering::Relaxed);
        if self.out.send(line.into()).is_err() {
            self.spec.backlog.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Like [`State::send`], ahead of everything queued and unpaced: a PONG
    /// stuck behind a long paste is a ping timeout.
    fn send_now(&self, line: impl Into<String>) {
        self.spec.backlog.fetch_add(1, Ordering::Relaxed);
        if self.urgent.send(line.into()).is_err() {
            self.spec.backlog.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Send the PASS, NICK and USER that were held back (see `session`).
    fn release_registration(&mut self) {
        for line in std::mem::take(&mut self.held) {
            self.send(line);
        }
    }

    fn conn(&self) -> String {
        self.spec.id.clone()
    }

    fn casemapping(&self) -> &str {
        self.isupport.get("CASEMAPPING").map(String::as_str).unwrap_or("rfc1459")
    }

    fn fold(&self, s: &str) -> String {
        casefold(s, self.casemapping())
    }

    fn is_channel(&self, name: &str) -> bool {
        let types = self.isupport.get("CHANTYPES").map(String::as_str).unwrap_or("#&");
        name.chars().next().is_some_and(|c| types.contains(c))
    }

    fn is_me(&self, nick: &str) -> bool {
        self.fold(nick) == self.fold(&self.nick)
    }

    fn is_control(&self) -> bool {
        self.spec.bind.is_none() && self.enabled.contains("soju.im/bouncer-networks")
    }

    fn sasl_wanted(&self) -> bool {
        let s = &self.spec.server;
        match s.sasl {
            SaslMechanism::Plain => !s.sasl_password.is_empty(),
            SaslMechanism::External => !s.client_cert.trim().is_empty(),
            SaslMechanism::None => false,
        }
    }

    fn sasl_offered(&self) -> Vec<String> {
        self.available.get("sasl").map(|v| v.split(',').filter(|m| !m.is_empty()).map(|m| m.to_ascii_uppercase()).collect()).unwrap_or_default()
    }

    fn request_caps(&mut self, offered: impl Iterator<Item = String>) {
        let mut want: Vec<String> = offered
            .filter(|c| {
                WANTED_CAPS.contains(&c.as_str())
                    || (c == "sasl" && self.sasl_wanted() && !self.registered)
                    || (c == "soju.im/bouncer-networks-notify" && self.spec.bind.is_none())
            })
            .filter(|c| !self.enabled.contains(c))
            .collect();
        want.sort();
        want.dedup();
        // Keep each REQ comfortably under the 512-byte line limit.
        let mut chunk = String::new();
        let mut chunks = Vec::new();
        for cap in want {
            if chunk.len() + cap.len() > 400 {
                chunks.push(std::mem::take(&mut chunk));
            }
            if !chunk.is_empty() {
                chunk.push(' ');
            }
            chunk.push_str(&cap);
        }
        if !chunk.is_empty() {
            chunks.push(chunk);
        }
        self.reqs_outstanding += chunks.len();
        for c in chunks {
            self.send(format!("CAP REQ :{c}"));
        }
    }

    fn maybe_end_cap(&mut self) {
        if self.cap_ended || self.registered || self.reqs_outstanding > 0 || self.sasl.is_some() {
            return;
        }
        if self.enabled.contains("sasl") && self.sasl_wanted() {
            self.start_sasl();
            return;
        }
        self.finish_cap();
    }

    fn start_sasl(&mut self) {
        let s = &self.spec.server;
        let offered = self.sasl_offered();
        let scram = [Hash::Sha512, Hash::Sha256].into_iter().find(|h| offered.iter().any(|m| m == h.mechanism()));
        let mech = match (&s.sasl, scram) {
            (SaslMechanism::External, _) => Sasl::External,
            (_, Some(hash)) => self.scram(hash),
            _ => Sasl::Plain,
        };
        self.begin_mechanism(mech);
    }

    fn scram(&self, hash: Hash) -> Sasl {
        Sasl::Scram(Box::new(Scram::new(hash, self.sasl_user(), &self.spec.server.sasl_password)))
    }

    /// The hash of the SCRAM exchange under way, if one is.
    fn scram_hash(&self) -> Option<Hash> {
        match &self.sasl {
            Some(Sasl::Scram(s)) => Some(s.hash()),
            Some(Sasl::Deriving(hash)) => Some(*hash),
            _ => None,
        }
    }

    fn begin_mechanism(&mut self, mech: Sasl) {
        let name = match &mech {
            Sasl::Plain => "PLAIN",
            Sasl::External => "EXTERNAL",
            Sasl::Scram(s) => s.hash().mechanism(),
            Sasl::Deriving(hash) => hash.mechanism(),
        };
        self.sasl = Some(mech);
        self.sasl_step = 0;
        self.sasl_in.clear();
        self.send(format!("AUTHENTICATE {name}"));
    }

    fn sasl_user(&self) -> &str {
        let s = &self.spec.server;
        if s.sasl_username.is_empty() {
            &s.nick
        } else {
            &s.sasl_username
        }
    }

    /// Send a SASL payload, base64-encoded and split into 400-byte chunks.
    fn send_sasl(&self, payload: &[u8]) {
        if payload.is_empty() {
            self.send("AUTHENTICATE +");
            return;
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
        let bytes = encoded.as_bytes();
        for chunk in bytes.chunks(400) {
            self.send(format!("AUTHENTICATE {}", std::str::from_utf8(chunk).unwrap_or("")));
        }
        if bytes.len().is_multiple_of(400) {
            self.send("AUTHENTICATE +");
        }
    }

    fn handle_authenticate(&mut self, data: &str) {
        if data != "+" {
            self.sasl_in.push_str(data);
            if data.len() == 400 {
                return; // More chunks follow.
            }
        }
        let raw = std::mem::take(&mut self.sasl_in);
        let challenge = base64::engine::general_purpose::STANDARD.decode(raw).unwrap_or_default();
        let challenge = String::from_utf8_lossy(&challenge).to_string();
        let user = self.sasl_user().to_string();
        let password = self.spec.server.sasl_password.clone();
        let step = self.sasl_step;
        self.sasl_step += 1;
        let answer: Result<Option<Vec<u8>>, String> = match self.sasl.take() {
            Some(Sasl::Scram(mut scram)) if step == 1 => {
                // PBKDF2 at a server's iteration count would stall every
                // connection sharing this worker thread.
                self.sasl = Some(Sasl::Deriving(scram.hash()));
                let done = self.derived.clone();
                tokio::task::spawn_blocking(move || {
                    let answer = scram.client_final(&challenge);
                    let _ = done.send((scram, answer));
                });
                return;
            }
            Some(mech) => {
                let answer = match &mech {
                    Sasl::Plain => Ok(Some(format!("{user}\0{user}\0{password}").into_bytes())),
                    Sasl::External => Ok(Some(Vec::new())),
                    Sasl::Scram(scram) if step == 0 => Ok(Some(scram.client_first().into_bytes())),
                    Sasl::Scram(scram) => scram.verify(&challenge).map(|_| Some(Vec::new())),
                    // The server spoke out of turn; the answer in the making stands.
                    Sasl::Deriving(_) => Ok(None),
                };
                self.sasl = Some(mech);
                answer
            }
            None => Ok(None),
        };
        self.sasl_answer(answer);
    }

    /// The key derivation started in `handle_authenticate` has finished.
    fn scram_derived(&mut self, (scram, answer): Derived) {
        // Unless the server gave up on the exchange meanwhile.
        if matches!(self.sasl, Some(Sasl::Deriving(_))) {
            self.sasl = Some(Sasl::Scram(scram));
            self.sasl_answer(answer.map(|s| Some(s.into_bytes())));
        }
    }

    fn sasl_answer(&mut self, answer: Result<Option<Vec<u8>>, String>) {
        match answer {
            Ok(Some(payload)) => self.send_sasl(&payload),
            Ok(None) => {}
            Err(e) => {
                log::warn!("{}: SASL aborted: {e}", self.spec.id);
                self.forward(Message::new("FAIL", &["AUTHENTICATE", "SCRAM", &format!("SCRAM failed: {e}")]));
                self.send("AUTHENTICATE *");
            }
        }
    }

    /// "Require SASL" is on and we are not logged in.
    fn sasl_missing(&self) -> bool {
        let s = &self.spec.server;
        s.sasl_required && s.sasl != SaslMechanism::None && !self.sasl_ok
    }

    /// Leave rather than register (and join channels) without the account,
    /// which would show the user's address uncloaked.
    fn refuse_without_sasl(&mut self) {
        let why = match self.sasl_error.take() {
            Some(e) => format!("SASL authentication failed ({e})"),
            None if !self.sasl_wanted() => "no SASL credentials are set".to_string(),
            None if !self.available.contains_key("sasl") => "the server does not offer SASL".to_string(),
            None => "SASL authentication did not complete".to_string(),
        };
        self.send_now("QUIT :SASL authentication required");
        self.fatal = Some(format!("{why}; this server is set to require it, so the connection was closed"));
    }

    fn finish_cap(&mut self) {
        if self.cap_ended || self.fatal.is_some() {
            return;
        }
        if self.sasl_missing() {
            return self.refuse_without_sasl();
        }
        // The address may lead to something other than the bouncer it used to:
        // registering there would sign on once for every network it had.
        if self.spec.bind.is_some() && !self.enabled.contains("soju.im/bouncer-networks") {
            self.gone = true;
            return self.send_now("QUIT");
        }
        self.cap_ended = true;
        if let Some(netid) = &self.spec.bind {
            self.send(format!("BOUNCER BIND {netid}"));
        }
        // Someone away stays away across a reconnect, with no moment present.
        if self.enabled.contains("draft/pre-away") && !self.is_control() {
            if let Some(reason) = &self.carry.away {
                self.send(format!("AWAY :{reason}"));
            }
        }
        self.send("CAP END");
    }

    fn caps_event(&self) {
        self.emitter.emit(Event::Caps { conn: self.conn(), caps: self.enabled.iter().cloned().collect(), cap_values: self.cap_values() });
    }

    /// Values of enabled caps that advertise one (e.g. draft/multiline limits).
    fn cap_values(&self) -> BTreeMap<String, String> {
        self.enabled.iter().filter_map(|c| self.available.get(c).filter(|v| !v.is_empty()).map(|v| (c.clone(), v.clone()))).collect()
    }

    /// React to an advertised STS policy. Returns true when the connection
    /// must be dropped and re-established over TLS.
    fn check_sts(&mut self) -> bool {
        let Some(value) = self.available.get("sts") else { return false };
        let attrs: HashMap<&str, &str> = value.split(',').map(|kv| kv.split_once('=').unwrap_or((kv, ""))).collect();
        let s = &self.spec.server;
        if !self.secure {
            if s.websocket {
                return false;
            }
            if let Some(port) = attrs.get("port").and_then(|p| parse_port(p)) {
                self.sts_upgrade = Some(port);
                return true;
            }
        } else if !s.accept_invalid_certs || !s.pinned_cert_sha256.trim().is_empty() {
            // Only persist a policy learned over a verified TLS connection.
            if let Some(duration) = attrs.get("duration").and_then(|d| parse_duration(d)) {
                self.spec.db.set_sts_policy(s.host.trim(), self.port, duration);
            }
        }
        false
    }

    /// A command from the app. `Some` ends the session.
    fn command(&mut self, cmd: Cmd) -> Option<End> {
        match cmd {
            Cmd::Send(lines) => {
                for l in lines {
                    self.carry.note(&l);
                    // Before registration only draft/pre-away takes an AWAY,
                    // and then `finish_cap` sends what was noted.
                    let pre_away = self.cap_ended && self.enabled.contains("draft/pre-away");
                    if !self.registered && !pre_away && Message::parse(&l).is_some_and(|m| m.command == "AWAY") {
                        continue;
                    }
                    if is_quit(&l) {
                        self.user_quit = true;
                    } else if !self.registered && !pre_away {
                        // The server would refuse it.
                        self.unsent.push(l);
                        continue;
                    }
                    self.log_outgoing(&l);
                    self.send(l);
                }
                None
            }
            Cmd::History { kind, target, line, reply } => {
                if !self.enabled.contains(kind.cap()) {
                    let _ = reply.send(Err("server does not support this request".into()));
                } else {
                    let id = self.next_id;
                    self.next_id += 1;
                    let label = self.enabled.contains("labeled-response").then(|| format!("h{id}"));
                    let line = match &label {
                        Some(l) => format!("@label={l} {line}"),
                        None => line,
                    };
                    let target = self.fold(&target);
                    self.pending.push(Pending { id, kind, target, label, assigned: false, messages: Vec::new(), reply });
                    self.send(line);
                }
                None
            }
            Cmd::Quit(reason) => {
                self.send_now(format!("QUIT :{}", reason.unwrap_or_else(|| "Hearth".into())));
                Some(End::Quit)
            }
            Cmd::Reconnect => {
                self.send_now("QUIT :Reconnecting");
                Some(End::Reconnect)
            }
        }
    }

    /// Returns Err to tear the session down.
    fn handle(&mut self, mut msg: Message) -> Result<()> {
        // Fold multiline batches into one message before any other routing.
        // The opening line is not stamped: without a time of its own, the
        // message takes its first line's.
        if msg.command == "BATCH" && msg.param(1) == "draft/multiline" {
            if let Some(r) = msg.param(0).strip_prefix('+') {
                self.multiline.insert(r.to_string(), Multiline { open: msg, parts: Vec::new() });
                return Ok(());
            }
        }
        // Stamp arrival time once so the UI and the local log agree on it.
        if !msg.tags.contains_key("time") {
            msg.tags.insert("time".into(), format_ms(now_ms()));
        }
        if msg.command == "BATCH" {
            let reference = msg.param(0);
            if let Some(ml) = reference.strip_prefix('-').and_then(|r| self.multiline.remove(r)) {
                return match ml.combine() {
                    Some(combined) => self.handle(combined),
                    None => Ok(()),
                };
            }
        }
        if let Some(ml) = msg.tag("batch").and_then(|b| self.multiline.get_mut(b)) {
            if ml.parts.len() < MAX_MULTILINE_LINES {
                ml.parts.push(msg);
            }
            return Ok(());
        }

        // Route messages that belong to a batch.
        if let Some(batch) = msg.tag("batch").map(str::to_string) {
            match self.batches.get(&batch).cloned() {
                Some(Route::Collect(id) | Route::Nested(id) | Route::Wrap(id)) if msg.command != "BATCH" => {
                    if msg.command == "FAIL" {
                        self.complete(id, Err(msg.params.last().cloned().unwrap_or_default()));
                    } else if let Some(p) = self.pending.iter_mut().find(|p| p.id == id) {
                        p.messages.push(msg);
                    }
                    return Ok(());
                }
                Some(Route::Label(label)) => {
                    msg.tags.entry("label".into()).or_insert(label);
                }
                _ => {}
            }
        }

        // A server without CAP answers the LS with an error instead of a list.
        if !self.held.is_empty() && !matches!(msg.command.as_str(), "CAP" | "NOTICE" | "PING") {
            self.release_registration();
        }
        match msg.command.as_str() {
            "PING" => self.send_now(Message::new("PONG", &msg.params.iter().map(String::as_str).collect::<Vec<_>>()).serialize()),
            "CAP" => {
                if self.handle_cap(&msg) {
                    return Err(anyhow!("upgrading to TLS as required by the server's STS policy"));
                }
            }
            "AUTHENTICATE" => self.handle_authenticate(msg.param(0)),
            "903" | "907" => {
                self.sasl = None;
                self.sasl_ok = true;
                self.finish_cap();
            }
            "904" if self.scram_hash().is_some() && !self.sasl_fell_back => {
                // Accounts without SCRAM credentials (common on Atheme) still
                // accept PLAIN; try it once before giving up. Without PLAIN,
                // the account may have credentials for the other hash.
                let offered = self.sasl_offered();
                let has = |m: &str| offered.iter().any(|o| o == m);
                let next = if offered.is_empty() || has("PLAIN") {
                    Some(Sasl::Plain)
                } else if self.scram_hash() == Some(Hash::Sha512) && has(Hash::Sha256.mechanism()) {
                    Some(self.scram(Hash::Sha256))
                } else {
                    None
                };
                if let Some(mech) = next {
                    self.sasl_fell_back = true;
                    self.begin_mechanism(mech);
                    return Ok(());
                }
                self.sasl = None;
                self.sasl_error = Some(msg.params.last().cloned().unwrap_or_default());
                self.finish_cap();
            }
            "902" | "904" | "905" | "906" => {
                self.sasl = None;
                self.sasl_error = Some(msg.params.last().cloned().unwrap_or_default());
                self.finish_cap();
            }
            // A server that ignores CAP welcomes us without it.
            "001" if self.sasl_missing() => self.refuse_without_sasl(),
            "001" if self.spec.bind.is_some() && !self.cap_ended => {
                self.gone = true;
                self.send_now("QUIT");
            }
            "PONG" if self.ping_open && msg.params.last().is_some_and(|t| t == PING_TOKEN) => {
                self.ping_open = false;
                self.emitter.emit(Event::Lag { conn: self.conn(), ms: self.ping_at.elapsed().as_millis() as u64 });
            }
            "001" => {
                self.registered = true;
                self.ping_at = Instant::now();
                self.nick = msg.param(0).to_string();
                self.emitter.emit(Event::Registered {
                    conn: self.conn(),
                    nick: self.nick.clone(),
                    caps: self.enabled.iter().cloned().collect(),
                    cap_values: self.cap_values(),
                });
                if self.enabled.contains("draft/metadata-2") && !self.is_control() {
                    self.send(format!("METADATA * SUB {METADATA_KEYS}"));
                }
                for l in std::mem::take(&mut self.unsent) {
                    self.log_outgoing(&l);
                    self.send(l);
                }
                self.emitter.emit(Event::Status { conn: self.conn(), status: Status::Connected, error: None, retry_in: None });
            }
            "005" => {
                let n = msg.params.len();
                for token in msg.params.iter().take(n.saturating_sub(1)).skip(1) {
                    if let Some(key) = token.strip_prefix('-') {
                        self.isupport.remove(key);
                    } else {
                        let (k, v) = token.split_once('=').unwrap_or((token, ""));
                        self.isupport.insert(k.to_string(), unescape_isupport(v));
                    }
                }
                self.emitter.emit(Event::Isupport { conn: self.conn(), isupport: self.isupport.clone() });
            }
            "376" | "422" if !self.welcomed => {
                self.welcomed = true;
                self.on_welcome();
            }
            "433" | "432" if !self.registered => {
                self.nick = fallback_nick(&self.nick);
                self.send(format!("NICK {}", self.nick));
            }
            "NICK" => {
                if let Some(src) = &msg.source {
                    if self.is_me(&src.nick) {
                        self.nick = msg.param(0).to_string();
                        self.save_session();
                    }
                }
            }
            "BATCH" => self.handle_batch(&msg),
            "ACK" => {
                if let Some(id) = msg.tag("label").and_then(|l| self.pending_by_label(l)) {
                    self.complete(id, Ok(Vec::new()));
                    return Ok(());
                }
            }
            "FAIL" if matches!(msg.param(0), "CHATHISTORY" | "SEARCH") => {
                if let Some(id) = self.pending_for_fail(&msg) {
                    self.complete(id, Err(msg.params.last().cloned().unwrap_or_default()));
                }
            }
            "BOUNCER" if msg.param(0) == "NETWORK" && self.is_control() => {
                if let Some(m) = self.manager.upgrade() {
                    let netid = msg.param(1).to_string();
                    if msg.param(2) == "*" {
                        m.remove_child(&self.spec.id, &netid);
                    } else {
                        let name = msg.param(2).split(';').find_map(|kv| kv.strip_prefix("name=")).map(unescape_tag);
                        self.spec.db.save_network(&child_id(&self.spec.id, &netid), &self.spec.id, &netid, name.as_deref());
                        m.ensure_child(&self.spec.server, &netid);
                        if let Some((_, seen)) = self.listing.as_mut().filter(|(r, _)| msg.tag("batch") == Some(r)) {
                            seen.insert(netid);
                        }
                    }
                }
            }
            "FAIL" if msg.param(0) == "BOUNCER" && msg.param(1) == "INVALID_NETID" && self.spec.bind.is_some() && !self.registered => self.gone = true,
            "ERROR" if self.user_quit => {
                self.forward(msg);
                return Err(anyhow!("quit"));
            }
            "ERROR" => {
                let reason = msg.param(0).to_string();
                self.forward(msg);
                return Err(anyhow!("{}", if reason.is_empty() { "server closed the connection".into() } else { reason }));
            }
            _ => {}
        }
        if self.gone {
            return Err(anyhow!("no such network"));
        }
        if let Some(reason) = &self.fatal {
            let reason = reason.clone();
            self.forward(msg);
            return Err(anyhow!(reason));
        }
        self.log_live(&msg);
        self.forward(msg);
        Ok(())
    }

    /// How the session ends when the link fails: a QUIT the user sent means
    /// they wanted out, so it must not be retried like a dropped connection.
    fn ended(&self, e: anyhow::Error) -> End {
        if self.user_quit {
            End::Quit
        } else {
            End::Error(e, self.registered)
        }
    }

    fn forward(&self, msg: Message) {
        self.emitter.emit(Event::Message { conn: self.conn(), msg });
    }

    /// Returns true when an STS upgrade is required.
    fn handle_cap(&mut self, msg: &Message) -> bool {
        let sub = msg.param(1).to_ascii_uppercase();
        let last = msg.params.last().cloned().unwrap_or_default();
        match sub.as_str() {
            "LS" => {
                self.ls_buffer.push(last);
                // A "*" before the list means more lines follow.
                if msg.params.len() >= 4 && msg.param(2) == "*" {
                    return false;
                }
                let all = std::mem::take(&mut self.ls_buffer).join(" ");
                for tok in all.split_whitespace() {
                    let (k, v) = tok.split_once('=').unwrap_or((tok, ""));
                    self.available.insert(k.to_string(), v.to_string());
                }
                if self.check_sts() {
                    return true;
                }
                self.release_registration();
                let offered: Vec<String> = self.available.keys().cloned().collect();
                self.request_caps(offered.into_iter());
                self.maybe_end_cap();
            }
            "ACK" => {
                for c in last.split_whitespace() {
                    match c.strip_prefix('-') {
                        Some(removed) => {
                            self.enabled.remove(removed);
                        }
                        None => {
                            self.enabled.insert(c.to_string());
                        }
                    }
                }
                self.reqs_outstanding = self.reqs_outstanding.saturating_sub(1);
                self.maybe_end_cap();
                self.caps_event();
            }
            "NAK" => {
                self.reqs_outstanding = self.reqs_outstanding.saturating_sub(1);
                self.maybe_end_cap();
            }
            "NEW" => {
                let mut offered = Vec::new();
                for tok in last.split_whitespace() {
                    let (k, v) = tok.split_once('=').unwrap_or((tok, ""));
                    self.available.insert(k.to_string(), v.to_string());
                    offered.push(k.to_string());
                }
                if offered.iter().any(|c| c == "sts") && self.check_sts() {
                    return true;
                }
                self.request_caps(offered.into_iter());
            }
            "DEL" => {
                for c in last.split_whitespace() {
                    self.available.remove(c);
                    self.enabled.remove(c);
                }
                self.caps_event();
            }
            _ => {}
        }
        false
    }

    fn pending_by_label(&self, label: &str) -> Option<u64> {
        self.pending.iter().find(|p| p.label.as_deref() == Some(label)).map(|p| p.id)
    }

    /// The oldest unlabeled request of `kind` still waiting for its batch,
    /// preferring one for `target`.
    fn unassigned(&self, kind: HistoryKind, target: Option<&str>) -> Option<u64> {
        let open = || self.pending.iter().filter(|p| !p.assigned && p.label.is_none() && p.kind == kind);
        target.and_then(|t| open().find(|p| p.target == t)).or_else(|| open().next()).map(|p| p.id)
    }

    fn pending_for_fail(&self, msg: &Message) -> Option<u64> {
        if let Some(id) = msg.tag("label").and_then(|l| self.pending_by_label(l)) {
            return Some(id);
        }
        let kind = match (msg.param(0), msg.param(2)) {
            ("SEARCH", _) => HistoryKind::Search,
            (_, "TARGETS") => HistoryKind::Targets,
            _ => HistoryKind::Messages,
        };
        // FAIL CHATHISTORY <code> <subcommand> [<target>] :<description>
        let target = (msg.params.len() > 4).then(|| self.fold(msg.param(3)));
        self.unassigned(kind, target.as_deref())
    }

    fn complete(&mut self, id: u64, result: Result<Vec<Message>, String>) {
        let Some(i) = self.pending.iter().position(|p| p.id == id) else { return };
        let p = self.pending.remove(i);
        if let (Ok(msgs), HistoryKind::Messages) = (&result, p.kind) {
            if self.spec.db.logging() {
                let mut page: Vec<Message> = msgs.iter().filter(|m| loggable(m) || matches!(m.command.as_str(), "QUIT" | "NICK")).cloned().collect();
                for m in &mut page {
                    m.tags.remove("batch");
                }
                self.spec.db.log_page(&self.spec.id, &p.target, page);
            }
        }
        let _ = p.reply.send(result);
    }

    fn handle_batch(&mut self, msg: &Message) {
        let reference = msg.param(0);
        if let Some(r) = reference.strip_prefix('+') {
            let kind = msg.param(1);
            if kind == "soju.im/bouncer-networks" && self.is_control() {
                self.listing = Some((r.to_string(), HashSet::new()));
            }
            let parent = msg.tag("batch").and_then(|b| self.batches.get(b)).cloned();
            let own = msg.tag("label").and_then(|l| self.pending_by_label(l));
            let route = if kind == "labeled-response" {
                match (own, msg.tag("label")) {
                    (Some(id), _) => Route::Wrap(id),
                    (None, Some(label)) => Route::Label(label.to_string()),
                    _ => Route::Other,
                }
            } else {
                let hkind = [HistoryKind::Messages, HistoryKind::Targets, HistoryKind::Search].into_iter().find(|k| k.batch_type() == kind);
                let id = hkind.and_then(|hk| {
                    own.or(match parent {
                        Some(Route::Wrap(id)) => Some(id),
                        _ => None,
                    })
                    .or_else(|| {
                        let target = (hk == HistoryKind::Messages).then(|| self.fold(msg.param(2)));
                        self.unassigned(hk, target.as_deref())
                    })
                });
                match (id, parent) {
                    (Some(id), _) => {
                        if let Some(p) = self.pending.iter_mut().find(|p| p.id == id) {
                            p.assigned = true;
                        }
                        Route::Collect(id)
                    }
                    (None, Some(Route::Label(l))) => Route::Label(l),
                    (None, Some(Route::Collect(id) | Route::Nested(id))) => Route::Nested(id),
                    _ => Route::Other,
                }
            };
            self.batches.insert(r.to_string(), route);
        } else if let Some(r) = reference.strip_prefix('-') {
            if let Some((_, seen)) = self.listing.take_if(|(open, _)| open == r) {
                if let Some(m) = self.manager.upgrade() {
                    m.keep_children(&self.spec.id, &seen);
                }
            }
            match self.batches.remove(r) {
                Some(Route::Collect(id)) | Some(Route::Wrap(id)) => {
                    let msgs = self.pending.iter_mut().find(|p| p.id == id).map(|p| std::mem::take(&mut p.messages));
                    if let Some(msgs) = msgs {
                        self.complete(id, Ok(msgs));
                    }
                }
                _ => {}
            }
        }
    }

    /// The buffer a message belongs in, case-folded, if it should be logged.
    fn log_target(&self, msg: &Message) -> Option<String> {
        let src = msg.source.as_ref();
        let target = msg.param(0);
        match msg.command.as_str() {
            "PRIVMSG" | "NOTICE" | "TAGMSG" => {
                let src = src?;
                // Server notices have no user part and usually a dotted name.
                if src.user.is_none() && (src.nick.contains('.') || !self.registered) {
                    return None;
                }
                let statusmsg = self.isupport.get("STATUSMSG").map(String::as_str).unwrap_or("");
                let mut t = target;
                // By character: a target can start with a multibyte one.
                while let Some(rest) = t.chars().next().filter(|c| statusmsg.contains(*c)).map(|c| &t[c.len_utf8()..]).filter(|rest| self.is_channel(rest)) {
                    t = rest;
                }
                if t.is_empty() || t == "*" {
                    return None;
                }
                let peer = if self.is_channel(t) || self.is_me(&src.nick) { t } else { &src.nick };
                Some(self.fold(peer))
            }
            "JOIN" | "PART" | "KICK" | "TOPIC" => Some(self.fold(target)),
            "MODE" if self.is_channel(target) => Some(self.fold(target)),
            _ => None,
        }
    }

    fn log_live(&mut self, msg: &Message) {
        if self.is_control() {
            return;
        }
        if msg.command == "REDACT" {
            self.spec.db.redact(&self.spec.id, msg.param(1));
            return;
        }
        // draft/channel-rename: the channel's saved log follows it.
        if msg.command == "RENAME" && self.is_channel(msg.param(0)) && self.is_channel(msg.param(1)) {
            self.spec.db.rename_target(&self.spec.id, &self.fold(msg.param(0)), &self.fold(msg.param(1)));
            return;
        }
        if !loggable(msg) {
            return;
        }
        let Some(target) = self.log_target(msg) else { return };
        if let Some(t) = msg.tag("time").and_then(parse_ms).filter(|t| *t <= latest_plausible()) {
            self.carry.last_seen = self.carry.last_seen.max(t);
        }
        if self.spec.db.logging() {
            self.spec.db.log(LogEntry { network: self.conn(), target, msg: msg.clone() });
        }
    }

    /// With znc.in/playback ZNC replays nothing by itself; ask for what was
    /// missed, rather than the whole buffer again on every reconnect.
    fn request_playback(&self) {
        let logged = self.spec.db.last_time(&self.spec.id, latest_plausible()).unwrap_or(0);
        // ZNC keeps microseconds and plays what is later than the time given,
        // so the millisecond we saw last is stepped over.
        let since = match self.carry.last_seen.max(logged) {
            0 => 0,
            t => t + 1,
        };
        self.send(format!("PRIVMSG *playback :PLAY * {}.{:03}", since / 1000, since % 1000));
    }

    /// Without echo-message the server never reflects our own messages, so
    /// log them as they are sent.
    fn log_outgoing(&mut self, line: &str) {
        if self.enabled.contains("echo-message") || self.is_control() || !self.spec.db.logging() {
            return;
        }
        let Some(mut msg) = Message::parse(line) else { return };
        // A multiline batch is logged as the one message it reads as.
        if msg.command == "BATCH" {
            let reference = msg.param(0).to_string();
            if let Some(r) = reference.strip_prefix('+').filter(|_| msg.param(1) == "draft/multiline") {
                msg.tags.remove("label");
                self.sent_multiline.insert(r.to_string(), Multiline { open: msg, parts: Vec::new() });
                return;
            }
            match reference.strip_prefix('-').and_then(|r| self.sent_multiline.remove(r)).and_then(Multiline::combine) {
                Some(combined) => msg = combined,
                None => return,
            }
        } else if let Some(ml) = msg.tag("batch").and_then(|b| self.sent_multiline.get_mut(b)) {
            ml.parts.push(msg);
            return;
        }
        if !matches!(msg.command.as_str(), "PRIVMSG" | "NOTICE") || !loggable(&msg) {
            return;
        }
        msg.source = Some(Source { nick: self.nick.clone(), user: Some(String::new()), host: None });
        msg.tags.insert("time".into(), format_ms(now_ms()));
        let target = self.fold(msg.param(0));
        self.spec.db.log(LogEntry { network: self.conn(), target, msg });
    }

    /// Keep what the app needs to show this connection before it is next up.
    fn save_session(&self) {
        if self.welcomed {
            let info = SessionInfo { nick: self.nick.clone(), caps: self.enabled.iter().cloned().collect(), isupport: self.isupport.clone() };
            self.spec.db.save_session(&self.spec.id, &self.spec.server.id, self.spec.bind.as_deref(), &info);
        }
    }

    fn on_welcome(&mut self) {
        self.save_session();
        if self.is_control() {
            return;
        }
        if self.enabled.contains("znc.in/playback") {
            self.request_playback();
        }
        // Bouncers restore channels themselves; only join when talking to a network directly.
        let s = &self.spec.server;
        if self.spec.bind.is_none() {
            let chans: Vec<&String> = s.autojoin.iter().filter(|c| !c.trim().is_empty()).collect();
            for group in chans.chunks(10) {
                let names: Vec<&str> = group.iter().map(|c| c.trim()).collect();
                self.send(format!("JOIN {}", names.join(",")));
            }
            for line in s.perform.iter().filter(|l| !l.trim().is_empty()) {
                let line = line.trim().trim_start_matches('/');
                self.send(line.replace("$nick", &self.nick));
            }
        }
    }
}

/// The latest time (ms) a message can claim and still count as seen: a
/// server's clock may run ahead of ours, but a time far in the future would
/// hide everything sent until then from ZNC's playback.
fn latest_plausible() -> i64 {
    now_ms() + 24 * 60 * 60 * 1000
}

/// An STS `port`: digits only, and a real port.
fn parse_port(v: &str) -> Option<u16> {
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())).then(|| v.parse().ok()).flatten()
}

/// An STS `duration` in seconds: an optional minus sign and digits.
fn parse_duration(v: &str) -> Option<i64> {
    let digits = v.strip_prefix('-').unwrap_or(v);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| v.parse().ok()).flatten()
}

/// Whether a raw line is a QUIT, labeled or not, in any letter case.
fn is_quit(line: &str) -> bool {
    Message::parse(line).is_some_and(|m| m.command == "QUIT")
}

/// Whether a message is worth keeping in the local log.
fn loggable(msg: &Message) -> bool {
    match msg.command.as_str() {
        "PRIVMSG" | "NOTICE" => {
            let body = msg.param(1);
            !body.starts_with('\x01') || body.starts_with("\x01ACTION")
        }
        "TAGMSG" => msg.tag("+draft/react").is_some(),
        "JOIN" | "PART" | "KICK" | "TOPIC" | "MODE" => true,
        _ => false,
    }
}

/// The nick to try when ours is taken: ours with '_' appended, or, at the
/// 30-character cap where appending changes nothing, with its last
/// character cycled so the same nick isn't retried forever.
fn fallback_nick(nick: &str) -> String {
    let next: String = format!("{nick}_").chars().take(30).collect();
    if next != nick {
        return next;
    }
    const CYCLE: &str = "_0123456789";
    let mut chars: Vec<char> = nick.chars().collect();
    let i = chars.pop().and_then(|c| CYCLE.find(c)).map_or(0, |i| (i + 1) % CYCLE.len());
    chars.push(CYCLE.as_bytes()[i] as char);
    chars.into_iter().collect()
}

fn unescape_isupport(v: &str) -> String {
    let mut out = String::new();
    let mut rest = v;
    while let Some(i) = rest.find("\\x") {
        out.push_str(&rest[..i]);
        let hex = rest.get(i + 2..i + 4).unwrap_or("");
        match u8::from_str_radix(hex, 16) {
            Ok(b) => {
                out.push(b as char);
                rest = &rest[i + 4..];
            }
            Err(_) => {
                out.push_str("\\x");
                rest = &rest[i + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

async fn session(
    spec: &Spec,
    upgrade: Option<u16>,
    rx: &mut mpsc::UnboundedReceiver<Cmd>,
    early: &mut Vec<Cmd>,
    carry: &mut Carry,
    emitter: &Emitter,
    manager: &Weak<Manager>,
) -> End {
    let s = &spec.server;
    let host = s.host.trim().to_string();
    // A remembered STS policy upgrades plaintext connections before they start.
    let policy = if !s.tls && !s.websocket { spec.db.sts_policy(&host) } else { None };
    let (tls, port) = match (upgrade, policy) {
        (Some(port), _) => (true, port),
        (None, Some(p)) => (true, p.port),
        _ => (s.tls, s.port),
    };
    let ep = Endpoint::for_server(s, tls, port);
    // A QUIT while the link is being made gives up on it rather than waiting
    // out a connect timeout; anything else is handled once the link is up.
    let connecting = transport::connect(&ep);
    tokio::pin!(connecting);
    let (mut reader, writer) = loop {
        tokio::select! {
            res = &mut connecting => match res {
                Ok(rw) => break rw,
                Err(e) => return End::Error(e, false),
            },
            cmd = rx.recv() => match cmd {
                None | Some(Cmd::Quit(_)) => {
                    early.clear();
                    return End::Quit;
                }
                Some(cmd) => early.push(cmd),
            },
        }
    };
    emitter.emit(Event::Status { conn: spec.id.clone(), status: Status::Registering, error: None, retry_in: None });

    let (out_tx, out_rx) = mpsc::unbounded_channel::<String>();
    let (urgent_tx, urgent_rx) = mpsc::unbounded_channel::<String>();
    let (derived_tx, mut derived_rx) = mpsc::unbounded_channel::<Derived>();
    let throttle = spec.bind.is_none() && !s.websocket;
    spec.backlog.store(0, Ordering::Relaxed);
    let stop = Arc::new(Notify::new());
    let mut writer_task = tokio::spawn(write_loop(writer, out_rx, urgent_rx, throttle, spec.backlog.clone(), stop.clone()));

    let nick = if s.nick.trim().is_empty() { "hearth".to_string() } else { s.nick.trim().to_string() };
    let mut st = State {
        spec,
        carry,
        emitter,
        manager,
        out: out_tx,
        secure: tls,
        port,
        nick: nick.clone(),
        registered: false,
        welcomed: false,
        available: BTreeMap::new(),
        enabled: BTreeSet::new(),
        ls_buffer: Vec::new(),
        reqs_outstanding: 0,
        cap_ended: false,
        isupport: BTreeMap::new(),
        batches: HashMap::new(),
        multiline: HashMap::new(),
        sent_multiline: HashMap::new(),
        pending: Vec::new(),
        next_id: 1,
        sasl: None,
        sasl_step: 0,
        sasl_in: String::new(),
        sasl_fell_back: false,
        sasl_ok: false,
        sasl_error: None,
        fatal: None,
        sts_upgrade: None,
        user_quit: false,
        urgent: urgent_tx,
        derived: derived_tx,
        ping_at: Instant::now(),
        ping_open: false,
        held: Vec::new(),
        unsent: Vec::new(),
        listing: None,
        gone: false,
    };

    st.send("CAP LS 302");
    let username = if s.username.trim().is_empty() { nick.clone() } else { s.username.trim().to_string() };
    let realname = if s.realname.trim().is_empty() { nick.clone() } else { s.realname.trim().to_string() };
    if !s.password.is_empty() {
        st.held.push(format!("PASS {}", s.password));
    }
    st.held.push(format!("NICK {nick}"));
    st.held.push(Message::new("USER", &[&username, "0", "*", &realname]).serialize());
    // In plaintext the password waits for the capability list: a server with
    // an STS policy is reconnected to over TLS before the password is sent.
    let hold = !tls && !s.websocket && !s.password.is_empty();
    if !hold {
        st.release_registration();
    }
    // A server that ignores CAP gets the registration anyway.
    let held_too_long = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(held_too_long);

    let started = Instant::now();
    // Anything read since the last PING shows the link is alive.
    let mut heard = true;
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut writer_finished = false;

    let mut ended = None;
    for cmd in early.drain(..) {
        if let Some(end) = st.command(cmd) {
            ended = Some(end);
            break;
        }
    }

    let end = loop {
        if let Some(end) = ended.take() {
            break end;
        }
        tokio::select! {
            line = reader.next_line() => match line {
                Ok(Some(line)) => {
                    heard = true;
                    let Some(msg) = Message::parse(&line) else { continue };
                    if let Err(e) = st.handle(msg) {
                        if st.gone {
                            break End::Gone;
                        }
                        if let Some(port) = st.sts_upgrade {
                            break End::Upgrade(port);
                        }
                        if let Some(reason) = st.fatal.take() {
                            break End::Fatal(reason);
                        }
                        break st.ended(e);
                    }
                }
                Ok(None) => break st.ended(anyhow!("connection closed by server")),
                Err(e) => break st.ended(e),
            },
            cmd = rx.recv() => match cmd {
                None => break End::Quit,
                Some(cmd) => ended = st.command(cmd),
            },
            Some(derived) = derived_rx.recv() => st.scram_derived(derived),
            _ = &mut held_too_long, if !st.held.is_empty() => st.release_registration(),
            _ = tick.tick() => {
                if !st.registered {
                    if started.elapsed() > Duration::from_secs(60) {
                        break End::Error(anyhow!("registration timed out"), false);
                    }
                } else if !heard && st.ping_at.elapsed() >= PING_TIMEOUT {
                    break End::Error(anyhow!("ping timeout"), true);
                } else if st.ping_at.elapsed() >= PING_EVERY {
                    heard = false;
                    st.ping_at = Instant::now();
                    st.ping_open = true;
                    st.send_now(format!("PING :{PING_TOKEN}"));
                }
            },
            res = &mut writer_task => {
                writer_finished = true;
                let err = match res { Ok(Err(e)) => e, _ => anyhow!("writer stopped") };
                break st.ended(err);
            }
        }
    };

    for p in st.pending.drain(..) {
        let _ = p.reply.send(Err("disconnected".into()));
    }
    // Let the writer flush (e.g. QUIT) before the socket drops.
    drop(st);
    if !writer_finished && tokio::time::timeout(Duration::from_secs(2), &mut writer_task).await.is_err() {
        // Still pacing or blocked on the socket. It must not send, or count a
        // line, once the next session starts, so it is stopped and waited for
        // rather than left running.
        stop.notify_one();
        if tokio::time::timeout(Duration::from_secs(1), &mut writer_task).await.is_err() {
            writer_task.abort();
            let _ = (&mut writer_task).await;
        }
    }
    // The write side is closed, but the server may still be sending. Closing
    // the read side with input unread would reset the connection, and Windows
    // discards what the peer has not read yet, such as our QUIT. So keep
    // reading until the peer closes, within reason.
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(3), async { while let Ok(Some(_)) = reader.next_line().await {} }).await;
    });
    end
}

async fn write_loop(
    mut writer: LineWriter,
    mut rx: mpsc::UnboundedReceiver<String>,
    mut urgent: mpsc::UnboundedReceiver<String>,
    throttle: bool,
    backlog: Arc<AtomicUsize>,
    stop: Arc<Notify>,
) -> Result<()> {
    // Token bucket: bursts of 8, then one line every 400ms. Bouncers do their own pacing.
    let mut tokens: f64 = 8.0;
    let mut last = Instant::now();
    let result = loop {
        let (line, paced) = tokio::select! {
            biased;
            _ = stop.notified() => break Ok(()),
            Some(line) = urgent.recv() => (line, false),
            line = rx.recv() => match line {
                Some(line) => (line, throttle),
                None => break Ok(()),
            },
        };
        if paced {
            let now = Instant::now();
            tokens = (tokens + now.duration_since(last).as_secs_f64() / 0.4).min(8.0);
            last = now;
            if tokens < 1.0 {
                let wait = (1.0 - tokens) * 0.4;
                let wait = tokio::time::sleep(Duration::from_secs_f64(wait));
                tokio::pin!(wait);
                // Urgent lines go out while a paced one waits its turn.
                let stopped = loop {
                    tokio::select! {
                        biased;
                        _ = stop.notified() => break Some(Ok(())),
                        Some(first) = urgent.recv() => {
                            let sent = writer.send_line(&first).await;
                            backlog.fetch_sub(1, Ordering::Relaxed);
                            if sent.is_err() || is_quit(&first) {
                                break Some(sent);
                            }
                        }
                        _ = &mut wait => break None,
                    }
                };
                if let Some(result) = stopped {
                    break result;
                }
                tokens = 1.0;
                last = Instant::now();
            }
            tokens -= 1.0;
        }
        let quitting = is_quit(&line);
        let sent = tokio::select! {
            biased;
            _ = stop.notified() => break Ok(()),
            sent = writer.send_line(&line) => sent,
        };
        backlog.fetch_sub(1, Ordering::Relaxed);
        if let Err(e) = sent {
            break Err(e);
        }
        if quitting {
            // Nothing may follow a QUIT.
            break Ok(());
        }
    };
    // A half-close: the peer sees the end of our lines but can still talk.
    let _ = tokio::time::timeout(Duration::from_secs(1), writer.close()).await;
    result
}

pub fn spawn(spec: Spec, rx: mpsc::UnboundedReceiver<Cmd>, emitter: Emitter, manager: Arc<Manager>) -> JoinHandle<()> {
    let weak = Arc::downgrade(&manager);
    crate::runtime::spawn(run(spec, rx, emitter, weak))
}
