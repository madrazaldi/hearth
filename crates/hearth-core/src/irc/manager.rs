//! Owns every live connection. A server entry maps to one connection, or —
//! for a soju bouncer — a control connection plus one child per network.

use super::client::{self, Cmd, HistoryKind, Spec};
use super::events::{Emitter, Event};
use super::message::Message;
use crate::config::ServerConfig;
use crate::store::Db;
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// Lines a connection may have waiting for the socket before further sends
/// are refused. At the direct-connection pace of 2.5 lines/s this is minutes
/// of backlog, which only a flood (or a runaway paste) produces.
pub const MAX_BACKLOG: usize = 300;

const HISTORY_TIMEOUT: Duration = Duration::from_secs(30);

struct Entry {
    tx: mpsc::UnboundedSender<Cmd>,
    generation: u64,
    server: String,
    backlog: Arc<AtomicUsize>,
}

pub struct Manager {
    conns: Mutex<HashMap<String, Entry>>,
    emitter: Emitter,
    db: Arc<Db>,
    generation: AtomicU64,
    /// Connections that are still winding down, so shutdown can wait for
    /// their QUITs to go out.
    running: Mutex<Vec<JoinHandle<()>>>,
    me: std::sync::Weak<Manager>,
}

pub fn child_id(server: &str, netid: &str) -> String {
    format!("{server}/{netid}")
}

impl Manager {
    pub fn new(emitter: Emitter, db: Arc<Db>) -> Arc<Self> {
        Arc::new_cyclic(|me| Manager {
            conns: Mutex::new(HashMap::new()),
            emitter,
            db,
            generation: AtomicU64::new(1),
            running: Mutex::new(Vec::new()),
            me: me.clone(),
        })
    }

    fn spawn(&self, id: String, server: &ServerConfig, bind: Option<String>) {
        let Some(me) = self.me.upgrade() else { return };
        let mut conns = self.conns.lock().unwrap();
        // A network's connection only lives beside its bouncer's own, which may have been closed meanwhile.
        if conns.contains_key(&id) || (bind.is_some() && !conns.contains_key(&server.id)) {
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        let backlog = Arc::new(AtomicUsize::new(0));
        conns.insert(id.clone(), Entry { tx, generation, server: server.id.clone(), backlog: backlog.clone() });
        drop(conns);

        self.emitter.emit(Event::ConnAdded {
            conn: id.clone(),
            server: server.id.clone(),
            parent: bind.as_ref().map(|_| server.id.clone()),
            netid: bind.clone(),
        });
        let spec = Spec { id, server: server.clone(), bind, generation, db: self.db.clone(), backlog, jitter: true };
        let task = client::spawn(spec, rx, self.emitter.clone(), me);
        let mut running = self.running.lock().unwrap();
        running.retain(|t| !t.is_finished());
        running.push(task);
    }

    pub fn connect(&self, server: &ServerConfig) {
        self.spawn(server.id.clone(), server, None);
    }

    /// Connect a bouncer network, unless it is already.
    pub fn ensure_child(&self, server: &ServerConfig, netid: &str) {
        self.spawn(child_id(&server.id, netid), server, Some(netid.to_string()));
    }

    /// The bouncer no longer has this network.
    pub fn remove_child(&self, server: &str, netid: &str) {
        let id = child_id(server, netid);
        self.quit(&id, None);
        self.db.forget_network(&id);
    }

    /// The bouncer has listed every network it has: drop the ones it had before.
    pub fn keep_children(&self, server: &str, netids: &HashSet<String>) {
        for netid in self.db.known_networks(server) {
            if !netids.contains(&netid) {
                self.remove_child(server, &netid);
            }
        }
    }

    fn quit(&self, id: &str, reason: Option<String>) {
        let removed = self.conns.lock().unwrap().remove(id);
        if let Some(e) = removed {
            let _ = e.tx.send(Cmd::Quit(reason));
            self.emitter.emit(Event::ConnRemoved { conn: id.to_string() });
        }
    }

    /// Disconnect a server and all of its bouncer children.
    pub fn disconnect(&self, server: &str, reason: Option<String>) {
        let ids: Vec<String> = self.conns.lock().unwrap().iter().filter(|(_, e)| e.server == server).map(|(id, _)| id.clone()).collect();
        for id in ids {
            self.quit(&id, reason.clone());
        }
    }

    pub fn disconnect_all(&self) {
        let ids: Vec<String> = self.conns.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.quit(&id, None);
        }
    }

    pub fn reconnect(&self, server: &str) {
        for e in self.conns.lock().unwrap().values().filter(|e| e.server == server) {
            let _ = e.tx.send(Cmd::Reconnect);
        }
    }

    /// Restart every connection now: after the machine wakes or the network
    /// changes, their sockets are likely dead without knowing it yet.
    pub fn reconnect_all(&self) {
        for e in self.conns.lock().unwrap().values() {
            let _ = e.tx.send(Cmd::Reconnect);
        }
    }

    pub fn actor_finished(&self, id: &str, generation: u64) {
        let mut conns = self.conns.lock().unwrap();
        if conns.get(id).is_some_and(|e| e.generation == generation) {
            conns.remove(id);
            drop(conns);
            self.emitter.emit(Event::ConnRemoved { conn: id.to_string() });
        }
    }

    /// Resolves once every connection has finished closing, or after `max`.
    pub async fn drain(&self, max: Duration) {
        let tasks = std::mem::take(&mut *self.running.lock().unwrap());
        let _ = tokio::time::timeout(max, futures_util::future::join_all(tasks)).await;
    }

    /// Whether a connection with this id is live.
    pub fn has(&self, id: &str) -> bool {
        self.conns.lock().unwrap().contains_key(id)
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    fn sender(&self, conn: &str) -> Result<mpsc::UnboundedSender<Cmd>> {
        self.conns.lock().unwrap().get(conn).map(|e| e.tx.clone()).ok_or_else(|| anyhow!("no such connection"))
    }

    pub fn send(&self, conn: &str, lines: Vec<String>) -> Result<()> {
        let backlog = self.conns.lock().unwrap().get(conn).map(|e| e.backlog.load(Ordering::Relaxed)).unwrap_or(0);
        if backlog >= MAX_BACKLOG {
            return Err(anyhow!("too many lines waiting to be sent; try again in a moment"));
        }
        let lines = lines.into_iter().map(|l| l.replace(['\r', '\n'], " ")).filter(|l| !l.trim().is_empty()).collect();
        self.sender(conn)?.send(Cmd::Send(lines)).map_err(|_| anyhow!("connection closed"))
    }

    pub async fn history(&self, conn: &str, kind: HistoryKind, target: String, line: String) -> Result<Vec<Message>> {
        let (reply, rx) = oneshot::channel();
        self.sender(conn)?.send(Cmd::History { kind, target, line, reply }).map_err(|_| anyhow!("connection closed"))?;
        match tokio::time::timeout(HISTORY_TIMEOUT, rx).await {
            Ok(Ok(Ok(msgs))) => Ok(msgs),
            Ok(Ok(Err(e))) => Err(anyhow!(e)),
            Ok(Err(_)) => Err(anyhow!("connection closed")),
            Err(_) => Err(anyhow!("history request timed out")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> Arc<Manager> {
        Manager::new(Emitter::spawn(|_| {}), Arc::new(Db::memory().unwrap()))
    }

    /// Register a fake connection whose commands land in the returned receiver.
    fn fake(m: &Manager, id: &str, generation: u64) -> (mpsc::UnboundedReceiver<Cmd>, Arc<AtomicUsize>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let backlog = Arc::new(AtomicUsize::new(0));
        let entry = Entry { tx, generation, server: "s".into(), backlog: backlog.clone() };
        m.conns.lock().unwrap().insert(id.into(), entry);
        (rx, backlog)
    }

    #[test]
    fn send_is_refused_at_the_backlog_cap() {
        let m = manager();
        let (mut rx, backlog) = fake(&m, "s", 1);
        backlog.store(MAX_BACKLOG - 1, Ordering::Relaxed);
        m.send("s", vec!["A\rB\nC".into(), " ".into(), "D".into()]).unwrap();
        match rx.try_recv() {
            Ok(Cmd::Send(lines)) => assert_eq!(lines, ["A B C", "D"]),
            _ => panic!("expected a send"),
        }
        backlog.store(MAX_BACKLOG, Ordering::Relaxed);
        assert!(m.send("s", vec!["E".into()]).is_err());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stale_actors_do_not_remove_their_successor() {
        let m = manager();
        let (_rx, _) = fake(&m, "s", 2);
        m.actor_finished("s", 1);
        assert!(m.sender("s").is_ok());
        m.actor_finished("s", 2);
        assert!(m.sender("s").is_err());
    }

    #[test]
    fn disconnect_takes_children_along() {
        let m = manager();
        let (mut parent, _) = fake(&m, "s", 1);
        let (mut child, _) = fake(&m, &child_id("s", "7"), 2);
        let (mut other, _) = fake(&m, "o", 3);
        m.conns.lock().unwrap().get_mut("o").unwrap().server = "o".into();
        m.disconnect("s", Some("bye".into()));
        assert!(matches!(parent.try_recv(), Ok(Cmd::Quit(Some(r))) if r == "bye"));
        assert!(matches!(child.try_recv(), Ok(Cmd::Quit(Some(r))) if r == "bye"));
        assert!(other.try_recv().is_err());
        assert!(m.sender("o").is_ok());
    }
}
