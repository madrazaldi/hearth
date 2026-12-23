//! How long messages take to appear, measured with the real engine and client
//! state but no window, against a bouncer or server you run yourself.
//!
//! ```sh
//! HEARTH_HOST=localhost HEARTH_PORT=6667 HEARTH_USER=me HEARTH_PASS=… HEARTH_OPEN='#chan' \
//!     cargo run --release -p hearth-ffi --example loadtime -- <data dir> [quiet seconds]
//! ```
//!
//! Run it twice on one directory: the first run starts from nothing, the second as a relaunch.
//! It ends once nothing has arrived for the quiet time. Passwords stay in memory.

use hearth_core::config::{SaslMechanism, ServerConfig};
use hearth_core::irc::events::Event;
use hearth_core::secrets::MemoryKeychain;
use hearth_core::{CmdResult, Core, Pending};
use hearth_model::buffer::HistoryState;
use hearth_model::types::{ConnStatus, LineType};
use hearth_model::{App, BufId, BufferKind, Effect, Reply, ReqId};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

enum Msg {
    Events(Vec<Event>),
    Resolve(ReqId, Box<Result<Reply, String>>),
}

/// A buffer, the time of its newest message and how many it has loaded.
type Newest = (BufId, i64, usize);

struct Host {
    app: App,
    core: Core,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    remember: PathBuf,
    start: Instant,
    /// Time spent in the model, which the app does on its UI thread, and the longest single stretch.
    busy: Duration,
    longest: Duration,
    history: usize,
}

impl Host {
    fn open(dir: &Path) -> Host {
        let start = Instant::now();
        let (tx, rx) = channel();
        let events = tx.clone();
        let sink = move |b: &[Event]| drop(events.send(Msg::Events(b.to_vec())));
        let core = Core::open_with_keychain(&dir.join("config"), &dir.join("data"), Arc::new(MemoryKeychain::default()), sink).expect("open the engine");
        let remember = dir.join("active-buffer");
        let mut h = Host { app: App::new(), core, tx, rx, remember, start, busy: Duration::ZERO, longest: Duration::ZERO, history: 0 };
        let key = std::fs::read_to_string(&h.remember).ok();
        let config = h.core.get_config();
        h.work(|app| app.init(config, key));
        h
    }

    fn ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.
    }

    /// What the UI thread does for one change: the model's work, then the rows of the open buffer.
    fn work(&mut self, f: impl FnOnce(&mut App)) {
        let at = Instant::now();
        f(&mut self.app);
        if let Some(id) = self.app.active().cloned() {
            std::hint::black_box(self.app.timeline(&id, ""));
        }
        let took = at.elapsed();
        self.busy += took;
        self.longest = self.longest.max(took);
        loop {
            let effects = self.app.take_effects();
            if effects.is_empty() {
                break;
            }
            effects.into_iter().for_each(|e| self.execute(e));
        }
    }

    fn execute(&mut self, effect: Effect) {
        let core = self.core.clone();
        match effect {
            Effect::Send { conn, lines } => drop(core.send(&conn, lines)),
            Effect::Connect { server } => core.connect(&server).expect("connect"),
            Effect::Reset => core.reset(),
            Effect::RememberActive { key } => std::fs::write(&self.remember, key).unwrap(),
            Effect::SaveSettings { settings } => drop(core.save_settings(settings.to_value())),
            Effect::SaveBuffers { conn, buffers } => drop(core.save_buffers(&conn, buffers)),
            Effect::SaveServer { req, server } => self.request(req, core.save_server(server.0), Reply::Server),
            Effect::LoadSessions { req } => self.request(req, core.load_sessions(), Reply::Sessions),
            Effect::LogEvent { conn, targets, msg } => core.log_event(&conn, targets, msg),
            Effect::LoadBuffers { req, conn } => self.request(req, core.load_buffers(&conn), Reply::Buffers),
            Effect::History { req, conn, kind, target, line } => {
                self.history += 1;
                self.request(req, core.history(&conn, kind.as_str(), target, line), Reply::Messages)
            }
            Effect::LocalHistory { req, conn, target, before, after, limit } => {
                self.request(req, core.local_history(&conn, &target, before, after, limit), Reply::Messages)
            }
            _ => {}
        }
    }

    fn request<T: Send + 'static>(&self, req: ReqId, fut: Pending<CmdResult<T>>, wrap: fn(T) -> Reply) {
        let tx = self.tx.clone();
        hearth_core::runtime::spawn(async move { drop(tx.send(Msg::Resolve(req, Box::new(fut.await.map(wrap))))) });
    }

    /// Handle one message or timer. False once nothing came for `quiet`.
    fn step(&mut self, quiet: Duration) -> bool {
        let wait = self.app.next_wakeup().map_or(quiet, |at| Duration::from_millis((at - self.app.now()).max(1) as u64)).min(quiet);
        match self.rx.recv_timeout(wait) {
            Ok(Msg::Events(b)) => self.work(|app| app.handle_events(&b)),
            Ok(Msg::Resolve(req, r)) => self.work(|app| app.resolve(req, *r)),
            Err(RecvTimeoutError::Timeout) => {
                self.work(|app| app.tick());
                return wait < quiet;
            }
            Err(RecvTimeoutError::Disconnected) => return false,
        }
        true
    }

    /// Run until `done`, returning how long it took, or None after `max`.
    fn until(&mut self, max: Duration, mut done: impl FnMut(&App) -> bool) -> Option<f64> {
        let at = Instant::now();
        while !done(&self.app) {
            if at.elapsed() > max {
                return None;
            }
            self.step(Duration::from_millis(20));
        }
        Some(at.elapsed().as_secs_f64() * 1000.)
    }

    fn talk(app: &App, id: &BufId) -> usize {
        app.buffer(id).map_or(0, |b| b.lines().iter().filter(|l| l.kind == LineType::Privmsg).count())
    }

    /// Every channel, with the time of its newest message.
    fn newest(app: &App) -> Vec<Newest> {
        let ids = app.all_buffer_ids();
        ids.iter()
            .filter_map(|id| {
                app.buffer(id).filter(|b| b.kind == BufferKind::Channel).map(|b| (id.clone(), b.last_line().map_or(0, |l| l.time), Self::talk(app, id)))
            })
            .collect()
    }
}

fn find(app: &App, name: &str) -> Option<BufId> {
    app.all_buffer_ids().into_iter().find(|id| app.buffer(id).is_some_and(|b| b.name == name))
}

fn show(what: &str, ms: Option<f64>) {
    println!("{what:<44} {}", ms.map_or("—".into(), |m| format!("{m:8.0} ms")));
}

fn main() {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("a data directory"));
    let quiet = Duration::from_secs_f64(args.next().and_then(|a| a.parse().ok()).unwrap_or(1.5));
    let open = var("HEARTH_OPEN").expect("HEARTH_OPEN names a channel");
    let password = var("HEARTH_PASS").unwrap_or_default();
    // The keychain is a throwaway one, so the password goes into the config file of a directory that is one too.
    let config = dir.join("config/config.json");
    if !config.exists() {
        let user = var("HEARTH_USER").unwrap_or_else(|| "hearth".into());
        let server = ServerConfig {
            id: "bench".into(),
            name: "bench".into(),
            host: var("HEARTH_HOST").expect("HEARTH_HOST"),
            port: var("HEARTH_PORT").and_then(|p| p.parse().ok()).unwrap_or(6697),
            tls: var("HEARTH_TLS").is_some(),
            nick: user.clone(),
            sasl: if password.is_empty() { SaslMechanism::None } else { SaslMechanism::Plain },
            sasl_username: user,
            sasl_password: password.clone(),
            ..ServerConfig::default()
        };
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let text = serde_json::json!({ "servers": [server], "settings": {} });
        std::fs::write(&config, serde_json::to_string(&text).unwrap()).unwrap();
        std::fs::write(dir.join("server.json"), serde_json::to_string(&text).unwrap()).unwrap();
    } else {
        // The last run moved the password to its keychain, which is gone.
        std::fs::copy(dir.join("server.json"), &config).unwrap();
    }

    let mut h = Host::open(&dir);
    let (mut any, mut seen, mut wanted) = (None, None, None);
    let (mut sent, mut echoed): (Option<(f64, String)>, Option<f64>) = (None, None);
    let mut log: Vec<(f64, Vec<Newest>)> = Vec::new();
    loop {
        let more = h.step(quiet);
        let now = h.ms();
        if any.is_none() && h.app.all_buffer_ids().iter().any(|id| !id.is_server()) {
            any = Some(now);
        }
        if let Some(id) = find(&h.app, &open) {
            if wanted.is_none() {
                wanted = Some(now);
                h.work(|app| app.open(&id));
            }
            if seen.is_none() && Host::talk(&h.app, &id) > 0 {
                seen = Some(now);
            }
        }
        if sent.is_none() && var("HEARTH_SEND").is_some() {
            if let Some(id) = find(&h.app, &open).filter(|id| h.app.buffer(id).unwrap().joined && h.app.conn(&id.conn).unwrap().status == ConnStatus::Connected)
            {
                let text = format!("bench {}", h.app.now());
                sent = Some((now, text.clone()));
                h.work(|app| {
                    app.run_input(&id, &text, None);
                });
            }
        }
        if let (None, Some((at, text)), Some(id)) = (echoed, &sent, find(&h.app, &open)) {
            echoed = h.app.buffer(&id).unwrap().lines().iter().rev().any(|l| l.text == *text).then_some(now - at);
        }
        log.push((now, Host::newest(&h.app)));
        let waiting = sent.is_some() && echoed.is_none() && now < 60_000.;
        if !more && !waiting {
            break;
        }
    }
    let last = Host::newest(&h.app);
    // The first moment from which a buffer's newest message was the one it ended with.
    let fresh = |id: &BufId, t: i64| log.iter().find(|(_, l)| l.iter().any(|(i, at, n)| i == id && *at >= t && *n > 0)).map(|(ms, _)| *ms);
    let times: Vec<f64> = last.iter().filter_map(|(id, t, _)| fresh(id, *t)).collect();
    let id = find(&h.app, &open).expect("HEARTH_OPEN is a channel we are in");
    show("channels in the sidebar", any);
    show("open channel: first messages", seen);
    show("open channel: up to date", last.iter().find(|(i, ..)| *i == id).and_then(|(i, t, _)| fresh(i, *t)));
    show("every channel up to date", (times.len() == last.len()).then(|| times.iter().copied().fold(0., f64::max)));
    println!("{:<44} {:8}", "channels / messages loaded", format!("{} / {}", last.len(), last.iter().map(|l| l.2).sum::<usize>()));
    println!("{:<44} {:8}", "history requests", h.history);
    if sent.is_some() {
        show("a message sent on joining: until echoed", echoed);
    }
    show("model time on the UI thread", Some(h.busy.as_secs_f64() * 1000.));
    show("  longest single stretch", Some(h.longest.as_secs_f64() * 1000.));

    // Scrolling back: from asking for older lines to having them.
    for page in 1..=5 {
        if h.app.buffer(&id).unwrap().history == HistoryState::Done {
            break;
        }
        let n = h.app.buffer(&id).unwrap().lines().len();
        h.work(|app| app.viewport_changed(&id, false, true, false));
        let took = h.until(Duration::from_secs(8), |app| app.buffer(&id).unwrap().lines().len() > n);
        let now = h.app.buffer(&id).unwrap().lines().len();
        show(&format!("scroll back, page {page} (+{})", now - n), took);
    }
    h.core.close();
}
