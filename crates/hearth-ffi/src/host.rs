//! The host loop, as `hearth-app/src/host` runs it on the desktop, minus GPUI:
//! the model meets the engine (or the scripted mock), the clock and the OS.
//!
//! All model state sits behind one mutex. Calls from Swift lock it on the
//! caller's thread; engine events, request answers and timers are handled on
//! the loop thread. After any change the `changed` callback fires and Swift
//! reads a fresh snapshot.

use hearth_core::irc::events::Event;
use hearth_core::{CmdResult, Core, Pending};
use hearth_model::effect::NotifyTarget;
use hearth_model::mock::{MockBackend, MockOptions};
use hearth_model::state::ToastKind;
use hearth_model::{App, Effect, Reply, ReqId};
use serde::Serialize;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// What the app has to do on the OS side; Swift drains these with every snapshot.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum OsEffect {
    Notify {
        title: String,
        body: String,
        tag: u64,
    },
    Badge {
        count: u32,
    },
    OpenUrl {
        url: String,
    },
    Copy {
        text: String,
    },
    /// A file the engine wrote (an export), for the share sheet.
    FileReady {
        path: String,
    },
}

enum Backend {
    Real(Core),
    Mock(Box<MockBackend>),
}

// Answers are the big variant and pass through once each; boxing them would buy nothing.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Msg {
    Events(Vec<Event>),
    Resolve(ReqId, Result<Reply, String>),
    Toast(String),
    Os(OsEffect),
    /// Something changed from a call: recompute the next wake-up and notify.
    Kick,
    Stop,
}

pub struct Host {
    pub app: App,
    backend: Backend,
    tx: Sender<Msg>,
    pub(crate) outbox: Vec<OsEffect>,
    notified: VecDeque<(u64, NotifyTarget)>,
    next_tag: u64,
    remember: Option<PathBuf>,
    /// The revision Swift was last told about.
    told: u64,
    /// The buffer the message list last showed.
    pub(crate) shown: Option<hearth_model::BufId>,
    /// Whether the open buffer is on screen. The model's `focused` is the app being in front
    /// (presence, auto-away); on an iPhone showing the sidebar the open buffer is not, so its
    /// new lines should still notify and stay unread.
    pub(crate) chat_visible: bool,
}

/// What opens the host.
pub enum Boot {
    /// The engine, with its files in these directories.
    Real {
        config_dir: PathBuf,
        data_dir: PathBuf,
    },
    Mock(MockOptions),
}

pub struct Shared {
    host: Mutex<Host>,
    tx: Sender<Msg>,
    /// Cleared by `stop`, under its lock, so no call reaches Swift once `hearth_close` returns.
    changed: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    /// Open the host and start its loop thread. `changed` is called (from any thread) whenever there is something new to read.
    pub fn open(boot: Boot, changed: Box<dyn Fn() + Send + Sync>) -> Result<Arc<Shared>, String> {
        let (tx, rx) = channel::<Msg>();
        let mut app = App::new();
        let mut remember = None;
        let backend = match boot {
            Boot::Real { config_dir, data_dir } => {
                std::fs::create_dir_all(&config_dir).map_err(|e| e.to_string())?;
                std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
                let events = tx.clone();
                let core = Core::open(&config_dir, &data_dir, move |batch| drop(events.send(Msg::Events(batch.to_vec())))).map_err(|e| format!("{e:#}"))?;
                let path = data_dir.join("active-buffer");
                let key = std::fs::read_to_string(&path).ok().map(|s| s.trim().to_string());
                app.init(core.get_config(), key);
                remember = Some(path);
                Backend::Real(core)
            }
            Boot::Mock(opts) => Backend::Mock(Box::new(hearth_model::mock::start(&mut app, opts))),
        };
        let host = Host {
            app,
            backend,
            tx: tx.clone(),
            outbox: Vec::new(),
            notified: VecDeque::new(),
            // From the clock, so a notification left over from an earlier run matches nothing in this one.
            next_tag: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64),
            remember,
            told: u64::MAX,
            shown: None,
            chat_visible: true,
        };
        let shared = Arc::new(Shared { host: Mutex::new(host), tx, changed: Mutex::new(Some(changed)) });
        shared.lock().pump();
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new().name("hearth-host".into()).spawn(move || run(weak, rx)).map_err(|e| e.to_string())?;
        Ok(shared)
    }

    pub fn lock(&self) -> MutexGuard<'_, Host> {
        self.host.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `f` against the host, perform what it asked for, and tell Swift if anything changed.
    pub fn with<R>(&self, f: impl FnOnce(&mut Host) -> R) -> R {
        let r = {
            let mut h = self.lock();
            let r = f(&mut h);
            h.pump();
            r
        };
        let _ = self.tx.send(Msg::Kick);
        r
    }

    pub fn stop(&self) {
        *self.changed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = self.tx.send(Msg::Stop);
        if let Backend::Real(core) = &self.lock().backend {
            core.shutdown();
        }
    }
}

/// The loop thread: engine events, request answers and timers.
fn run(weak: std::sync::Weak<Shared>, rx: Receiver<Msg>) {
    loop {
        let Some(shared) = weak.upgrade() else { return };
        let wait = shared.lock().wait();
        drop(shared);
        let msg = match rx.recv_timeout(wait) {
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
        };
        let Some(shared) = weak.upgrade() else { return };
        let notify = {
            let mut h = shared.lock();
            match msg {
                Some(Msg::Events(batch)) => {
                    let present = h.app.focused;
                    h.app.focused = present && h.chat_visible;
                    h.app.handle_events(&batch);
                    h.app.focused = present;
                }
                Some(Msg::Resolve(req, result)) => h.app.resolve(req, result),
                Some(Msg::Toast(text)) => h.app.toast(text, ToastKind::Error),
                Some(Msg::Os(e)) => h.outbox.push(e),
                Some(Msg::Kick) | Some(Msg::Stop) => {}
                None => h.app.tick(),
            }
            if h.due() {
                h.app.tick();
            }
            h.pump();
            h.take_news()
        };
        if notify {
            if let Some(changed) = shared.changed.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                changed();
            }
        }
    }
}

impl Host {
    pub fn core(&self) -> Option<&Core> {
        match &self.backend {
            Backend::Real(core) => Some(core),
            Backend::Mock(_) => None,
        }
    }

    pub fn is_mock(&self) -> bool {
        matches!(self.backend, Backend::Mock(_))
    }

    fn next_wakeup(&self) -> Option<i64> {
        let mock = match &self.backend {
            Backend::Mock(m) => m.next_wakeup(),
            Backend::Real(_) => None,
        };
        [self.app.next_wakeup(), mock].into_iter().flatten().min()
    }

    fn due(&self) -> bool {
        self.next_wakeup().is_some_and(|at| at <= self.app.now())
    }

    /// How long the loop may sleep.
    fn wait(&self) -> Duration {
        let ms = self.next_wakeup().map_or(60_000, |at| (at - self.app.now()).clamp(1, 60_000));
        Duration::from_millis(ms as u64)
    }

    /// Whether Swift has something new to read since it was last told.
    fn take_news(&mut self) -> bool {
        let rev = self.app.revision();
        let news = rev != self.told || !self.outbox.is_empty();
        self.told = rev;
        news
    }

    /// Perform what the model asked for.
    pub fn pump(&mut self) {
        for _ in 0..16 {
            let effects = match &mut self.backend {
                Backend::Mock(mock) => mock.drive(&mut self.app),
                Backend::Real(_) => self.app.take_effects(),
            };
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                self.execute(effect);
            }
        }
    }

    /// A notification was tapped: open the buffer it was about, at its message.
    pub fn notification_tapped(&mut self, tag: u64) {
        let Some((_, target)) = self.notified.iter().find(|(t, _)| *t == tag).cloned() else { return };
        self.app.jump_to(&target.buf, target.time, target.msgid.as_deref());
    }

    /// Notifications outlive their usefulness quickly; taps on older ones just open the app.
    const NOTIFIED: usize = 64;

    fn remember_notification(&mut self, target: Option<NotifyTarget>) -> u64 {
        self.next_tag += 1;
        if let Some(target) = target {
            if self.notified.len() == Self::NOTIFIED {
                self.notified.pop_front();
            }
            self.notified.push_back((self.next_tag, target));
        }
        self.next_tag
    }

    fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::Notify { title, body, target } => {
                let tag = self.remember_notification(target);
                self.outbox.push(OsEffect::Notify { title, body, tag });
                return;
            }
            Effect::SetBadge { count } => return self.outbox.push(OsEffect::Badge { count }),
            Effect::OpenUrl { url } => return self.outbox.push(OsEffect::OpenUrl { url }),
            Effect::CopyText { text } => return self.outbox.push(OsEffect::Copy { text }),
            Effect::RememberActive { key } => {
                if let Some(path) = &self.remember {
                    let _ = std::fs::write(path, key);
                }
                return;
            }
            _ => {}
        }
        // The scripted backend answers everything else itself.
        let Backend::Real(core) = &self.backend else { return };
        let core = core.clone();
        match effect {
            Effect::Send { conn, lines } => {
                if let Err(e) = core.send(&conn, lines) {
                    self.app.send_failed(&conn, &e);
                }
            }
            Effect::Connect { server } => {
                if let Err(e) = core.connect(&server) {
                    self.app.toast_error(format!("Couldn't connect: {e}"));
                }
            }
            Effect::Disconnect { server, reason } => core.disconnect(&server, reason),
            Effect::Reconnect { server } => core.reconnect(&server),
            Effect::ReconnectAll => core.reconnect_all(),
            Effect::Reset => core.reset(),
            Effect::DeleteServer { id } => self.spawn_unit(core.delete_server(&id), "Couldn't delete the server"),
            Effect::SaveSettings { settings } => {
                if let Err(e) = core.save_settings(settings.to_value()) {
                    self.app.toast_error(format!("Couldn't save settings: {e}"));
                }
            }
            Effect::SaveBuffers { conn, buffers } => self.spawn_unit(core.save_buffers(&conn, buffers), "Couldn't save the buffer list"),
            Effect::SaveServer { req, server } => self.spawn_request(req, core.save_server(server.0), Reply::Server),
            Effect::LoadSessions { req } => self.spawn_request(req, core.load_sessions(), Reply::Sessions),
            Effect::LogEvent { conn, targets, msg } => core.log_event(&conn, targets, msg),
            Effect::LoadBuffers { req, conn } => self.spawn_request(req, core.load_buffers(&conn), Reply::Buffers),
            Effect::History { req, conn, kind, target, line } => self.spawn_request(req, core.history(&conn, kind.as_str(), target, line), Reply::Messages),
            Effect::LocalHistory { req, conn, target, before, after, limit } => {
                self.spawn_request(req, core.local_history(&conn, &target, before, after, limit), Reply::Messages)
            }
            Effect::Search { req, query } => self.spawn_request(req, core.search(query), Reply::Hits),
            Effect::ClearLogs { req } => self.spawn_request(req, core.clear_logs(), |()| Reply::Unit),
            Effect::ExportLog { req, conn, target, name, title, format, path } => {
                let fut = core.export_log(&conn, &target, &name, &title, format, path);
                let tx = self.tx.clone();
                hearth_core::runtime::spawn(async move {
                    let result = fut.await;
                    // The file lives in the app's sandbox: offer it to the share sheet.
                    if let Ok(path) = &result {
                        let _ = tx.send(Msg::Os(OsEffect::FileReady { path: path.clone() }));
                    }
                    let _ = tx.send(Msg::Resolve(req, result.map(Reply::Text)));
                });
            }
            Effect::LinkPreview { req, url } => self.spawn_request(req, core.link_preview(&url), Reply::Preview),
            Effect::Avatar { req, url } => self.spawn_request(req, core.avatar(&url), Reply::Text),
            Effect::GenerateCert { req, server } => self.app.resolve(req, core.generate_cert(&server).map(Reply::Cert)),
            Effect::CertInfo { req, path } => self.app.resolve(req, core.cert_info(&path).map(Reply::Cert)),
            Effect::UploadBytes { req, server, url, name, content_type, data } => {
                self.spawn_request(req, core.upload_bytes(&server, &url, &name, &content_type, data.0), Reply::Text)
            }
            Effect::SaveFile { req, path, data } => self.spawn_request(req, core.save_file(&path, data.0), Reply::Text),
            Effect::UploadFile { req, server, url, path } => self.spawn_request(req, core.upload_file(&server, &url, &path), Reply::Text),
            Effect::Notify { .. } | Effect::SetBadge { .. } | Effect::OpenUrl { .. } | Effect::CopyText { .. } | Effect::RememberActive { .. } => {}
        }
    }

    /// Await a request on the engine's runtime and answer the model on the loop thread.
    fn spawn_request<T: Send + 'static>(&self, req: ReqId, fut: Pending<CmdResult<T>>, wrap: fn(T) -> Reply) {
        let tx = self.tx.clone();
        hearth_core::runtime::spawn(async move {
            let _ = tx.send(Msg::Resolve(req, fut.await.map(wrap)));
        });
    }

    /// Await a command whose only news is a failure, shown as a toast.
    fn spawn_unit(&self, fut: Pending<CmdResult<()>>, what: &'static str) {
        let tx = self.tx.clone();
        hearth_core::runtime::spawn(async move {
            if let Err(e) = fut.await {
                let _ = tx.send(Msg::Toast(format!("{what}: {e}")));
            }
        });
    }
}
