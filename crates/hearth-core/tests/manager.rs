//! The connection manager: soju bouncer children, send limits, and actor
//! lifetimes.

mod common;

use common::*;
use hearth_core::irc::events::Event;
use hearth_core::irc::manager::child_id;
use std::collections::HashMap;

const BOUNCER_CAPS: &str = "batch soju.im/bouncer-networks soju.im/bouncer-networks-notify";

fn added(e: &Event, id: &str) -> bool {
    matches!(e, Event::ConnAdded { conn, .. } if conn == id)
}

fn removed(e: &Event, id: &str) -> bool {
    matches!(e, Event::ConnRemoved { conn } if conn == id)
}

/// Register a bouncer child: it binds to its network before ending CAP.
async fn register_child(p: &mut Peer, netid: &str) {
    p.expect("CAP LS").await;
    p.send(&format!(":srv CAP * LS :{BOUNCER_CAPS}")).await;
    let req = p.expect("CAP REQ").await;
    assert!(!req.contains("bouncer-networks-notify"), "children don't need network updates: {req}");
    p.send(&format!(":srv CAP * ACK :{}", req.split_once(" :").unwrap().1)).await;
    assert_eq!(p.line().await, format!("BOUNCER BIND {netid}"));
    assert_eq!(p.line().await, "CAP END");
    p.welcome().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bouncer_networks_come_and_go_live() {
    let h = Harness::new().await;
    let mut server = h.server();
    server.autojoin = vec!["#a".into()];
    h.mgr.connect(&server);

    let mut control = Peer::accept(&h.listener).await;
    control.expect("CAP LS").await;
    control.send(&format!(":srv CAP * LS :{BOUNCER_CAPS}")).await;
    let req = control.expect("CAP REQ").await;
    assert!(req.contains("soju.im/bouncer-networks-notify"), "{req}");
    control.send(&format!(":srv CAP * ACK :{}", req.split_once(" :").unwrap().1)).await;
    assert_eq!(control.line().await, "CAP END");
    control.welcome().await;
    // The control connection joins nothing; each network does its own.
    control.assert_quiet().await;

    control.send("@batch=b :srv BOUNCER NETWORK 42 name=Libera;state=connected").await;
    let mut child = Peer::accept(&h.listener).await;
    let ev = wait_event(&h.events, "the child to be added", |e| added(e, "t/42")).await;
    let Event::ConnAdded { server, parent, netid, .. } = ev else { unreachable!() };
    assert_eq!((server.as_str(), parent.as_deref(), netid.as_deref()), ("t", Some("t"), Some("42")));
    register_child(&mut child, "42").await;
    // The bouncer restores channels, so the child doesn't autojoin either.
    child.assert_quiet().await;

    // Attribute updates for a known network don't spawn a second child.
    control.send(":srv BOUNCER NETWORK 42 state=disconnected").await;
    control.assert_quiet().await;
    assert!(Peer::try_accept(&h.listener, ms(200)).await.is_none());
    assert_eq!(count(&h.events, |e| added(e, "t/42")), 1);

    // Children log under their own id; the control connection logs nothing.
    child.send(":x!u@h PRIVMSG #chan :on libera").await;
    control.send(":x!u@h PRIVMSG #chan :on control").await;
    child.assert_quiet().await;
    control.assert_quiet().await;
    h.db.flush();
    assert_eq!(h.db.history("t/42", "#chan", None, 10).unwrap().len(), 1);
    assert!(h.db.history("t", "#chan", None, 10).unwrap().is_empty());

    // Only the control connection manages networks.
    child.send(":srv BOUNCER NETWORK 99 name=Other").await;
    child.assert_quiet().await;
    assert!(Peer::try_accept(&h.listener, ms(200)).await.is_none());

    // Removal quits the child exactly once.
    control.send(":srv BOUNCER NETWORK 42 *").await;
    assert_eq!(child.closed().await, vec!["QUIT :Hearth"]);
    wait_event(&h.events, "the child to be removed", |e| removed(e, "t/42")).await;
    control.assert_quiet().await;
    real_sleep(ms(50)).await;
    assert_eq!(count(&h.events, |e| removed(e, "t/42")), 1);
    assert!(h.mgr.send("t/42", vec!["PRIVMSG #a :x".into()]).is_err());

    // Re-adding it brings up a fresh child.
    control.send(":srv BOUNCER NETWORK 42 name=Libera").await;
    let mut child = Peer::accept(&h.listener).await;
    register_child(&mut child, "42").await;

    // Disconnecting the server takes its children down too.
    h.mgr.disconnect("t", Some("bye".into()));
    assert_eq!(control.closed().await, vec!["QUIT :bye"]);
    assert_eq!(child.closed().await.last().map(String::as_str), Some("QUIT :bye"));
}

/// Register the bouncer's own connection.
async fn register_control(p: &mut Peer) {
    p.expect("CAP LS").await;
    p.send(&format!(":srv CAP * LS :{BOUNCER_CAPS}")).await;
    let req = p.expect("CAP REQ").await;
    p.send(&format!(":srv CAP * ACK :{}", req.split_once(" :").unwrap().1)).await;
    assert_eq!(p.line().await, "CAP END");
    p.welcome().await;
}

/// The two connections a bouncer with one known network makes, whichever order they arrive in.
async fn accept_both(h: &Harness) -> (Peer, Peer) {
    (Peer::accept(&h.listener).await, Peer::accept(&h.listener).await)
}

#[tokio::test(flavor = "multi_thread")]
async fn known_networks_connect_without_waiting_for_the_bouncer_to_list_them() {
    let h = Harness::new().await;
    h.db.save_network("t/7", "t", "7", Some("Libera"));
    h.db.save_network("t/8", "t", "8", Some("Gone"));
    h.db.flush();
    h.mgr.connect(&h.server());
    let mut peers = vec![Peer::accept(&h.listener).await, Peer::accept(&h.listener).await, Peer::accept(&h.listener).await];
    // None has registered yet, so none waited for another.
    wait_count(&h.events, 2, |e| added(e, "t/7") || added(e, "t/8")).await;

    // Which socket is whose shows once they bind.
    let mut control = None;
    let mut children = HashMap::new();
    for mut p in peers.drain(..) {
        p.expect("CAP LS").await;
        p.send(&format!(":srv CAP * LS :{BOUNCER_CAPS}")).await;
        let req = p.expect("CAP REQ").await;
        p.send(&format!(":srv CAP * ACK :{}", req.split_once(" :").unwrap().1)).await;
        match p.line().await.strip_prefix("BOUNCER BIND ") {
            Some(netid) => {
                assert_eq!(p.line().await, "CAP END");
                children.insert(netid.to_string(), p);
            }
            None => control = Some(p),
        }
    }
    let mut control = control.expect("the bouncer's own connection");
    children.get_mut("7").unwrap().welcome().await;
    control.welcome().await;
    // The bouncer lists what it has now: 8 was deleted elsewhere, 9 is new.
    control.send("BATCH +n soju.im/bouncer-networks").await;
    control.send("@batch=n BOUNCER NETWORK 7 name=Libera;state=connected").await;
    control.send("@batch=n BOUNCER NETWORK 9 name=OFTC;state=connected").await;
    control.send("BATCH -n").await;
    wait_event(&h.events, "the deleted network to go", |e| removed(e, "t/8")).await;
    wait_event(&h.events, "the new network", |e| added(e, "t/9")).await;
    assert_eq!(count(&h.events, |e| added(e, "t/7")), 1);
    assert_eq!(count(&h.events, |e| removed(e, "t/7")), 0);
    h.db.flush();
    assert_eq!(h.db.known_networks("t"), ["7", "9"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_network_the_bouncer_refuses_is_dropped_and_forgotten() {
    let h = Harness::new().await;
    h.db.save_network("t/7", "t", "7", None);
    h.db.flush();
    h.mgr.connect(&h.server());
    let (a, b) = accept_both(&h).await;
    for mut p in [a, b] {
        p.expect("CAP LS").await;
        p.send(&format!(":srv CAP * LS :{BOUNCER_CAPS}")).await;
        let req = p.expect("CAP REQ").await;
        p.send(&format!(":srv CAP * ACK :{}", req.split_once(" :").unwrap().1)).await;
        if p.line().await == "BOUNCER BIND 7" {
            p.send("FAIL BOUNCER INVALID_NETID 7 :Unknown network ID").await;
        }
    }
    wait_event(&h.events, "the network to go", |e| removed(e, "t/7")).await;
    h.db.flush();
    assert!(h.db.known_networks("t").is_empty());
    assert!(Peer::try_accept(&h.listener, ms(300)).await.is_none(), "it is not retried");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_network_never_registers_where_there_is_no_bouncer() {
    let h = Harness::new().await;
    h.db.save_network("t/7", "t", "7", None);
    h.db.flush();
    h.mgr.connect(&h.server());
    let (mut a, mut b) = accept_both(&h).await;
    let mut ended = 0;
    for p in [&mut a, &mut b] {
        p.expect("CAP LS").await;
        p.send(":srv CAP * LS :batch").await;
        p.expect("CAP REQ").await;
        p.send(":srv CAP * ACK :batch").await;
        // One is the server's own connection, and goes on; the other leaves instead.
        match p.line().await.as_str() {
            "CAP END" => p.welcome().await,
            "QUIT" => ended += 1,
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!(ended, 1);
    wait_event(&h.events, "the network to go", |e| removed(e, "t/7")).await;
    assert_eq!(count(&h.events, |e| removed(e, "t")), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_connection_was_like_is_kept_for_the_next_start() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    let mut control = Peer::accept(&h.listener).await;
    register_control(&mut control).await;
    control.send("BOUNCER NETWORK 42 name=My\\sNet;state=connected").await;
    let mut child = Peer::accept(&h.listener).await;
    register_child(&mut child, "42").await;
    child.send(":me!u@h NICK other").await;
    child.assert_quiet().await;
    h.db.flush();
    let saved = h.db.sessions().unwrap();
    let kept: Vec<_> = saved.iter().map(|s| (s.network.as_str(), s.netid.as_deref(), s.name.as_str(), s.info.nick.as_str())).collect();
    assert_eq!(kept, [("t", None, "", "me"), ("t/42", Some("42"), "My Net", "other")]);
    assert!(saved[0].info.caps.contains(&"soju.im/bouncer-networks".to_string()));
}

#[test]
fn child_ids_nest_under_the_server() {
    assert_eq!(child_id("srv", "42"), "srv/42");
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_are_sanitised_and_bounded() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    let mut p = Peer::accept(&h.listener).await;
    p.register("").await;
    h.event(|m| m.command == "422").await;

    assert_eq!(h.mgr.send("nope", vec!["PING x".into()]).unwrap_err().to_string(), "no such connection");

    // Embedded line breaks can't smuggle in a second command; blank lines are dropped.
    h.mgr.send("t", vec!["PRIVMSG #a :one\r\nQUIT :x".into(), "".into(), "   ".into(), "PRIVMSG #a :two".into()]).unwrap();
    assert_eq!(p.line().await, "PRIVMSG #a :one  QUIT :x");
    assert_eq!(p.line().await, "PRIVMSG #a :two");

    // A flood far beyond what the pacing can drain is refused, not queued.
    let flood: Vec<String> = (0..400).map(|i| format!("PRIVMSG #a :{i}")).collect();
    h.mgr.send("t", flood).unwrap();
    let refused = must("the backlog cap to kick in", async {
        loop {
            match h.mgr.send("t", vec!["PRIVMSG #a :more".into()]) {
                Err(e) => return e.to_string(),
                Ok(()) => real_sleep(ms(5)).await,
            }
        }
    })
    .await;
    assert!(refused.contains("too many lines"), "{refused}");
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_restarts_the_session() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    let mut p = Peer::accept(&h.listener).await;
    p.register("").await;
    h.event(|m| m.command == "422").await;
    h.mgr.reconnect("t");
    assert_eq!(p.closed().await, vec!["QUIT :Reconnecting"]);
    let mut p = Peer::accept(&h.listener).await;
    p.expect("CAP LS").await;
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_all_restarts_every_session_including_one_waiting_to_retry() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    let mut up = Peer::accept(&h.listener).await;
    up.register("").await;
    h.event(|m| m.command == "422").await;

    // A second server whose link has just failed: it is in its backoff.
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = server_config(&other);
    cfg.id = "u".into();
    h.mgr.connect(&cfg);
    drop(Peer::accept(&other).await);
    wait_event(&h.events, "the second link to fail", |e| is_status(e, "u", hearth_core::irc::events::Status::Disconnected)).await;

    h.mgr.reconnect_all();
    assert_eq!(up.closed().await, vec!["QUIT :Reconnecting"]);
    Peer::accept(&h.listener).await.expect("CAP LS").await;
    // Well inside the two seconds (or more) it would otherwise have waited.
    Peer::try_accept(&other, ms(1000)).await.expect("the waiting connection to retry at once").expect("CAP LS").await;
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_actor_leaves_its_successor_alone() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    let mut old = Peer::accept(&h.listener).await;
    old.expect("USER").await;

    // Replace the connection before the old actor has wound down.
    h.mgr.disconnect("t", None);
    h.mgr.connect(&h.server());
    let mut new = Peer::accept(&h.listener).await;
    assert_eq!(old.closed().await, vec!["QUIT :Hearth"]);
    new.register("").await;
    h.event(|m| m.command == "422").await;

    real_sleep(ms(50)).await;
    assert_eq!(count(&h.events, |e| removed(e, "t")), 1, "only the explicit disconnect");
    h.mgr.send("t", vec!["PRIVMSG #a :still here".into()]).unwrap();
    assert_eq!(new.line().await, "PRIVMSG #a :still here");
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn connecting_twice_keeps_one_connection() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    h.mgr.connect(&h.server());
    let mut p = Peer::accept(&h.listener).await;
    p.expect("USER").await;
    assert!(Peer::try_accept(&h.listener, ms(200)).await.is_none());
    assert_eq!(count(&h.events, |e| added(e, "t")), 1);
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn drain_waits_for_connections_to_say_goodbye() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    let mut p = Peer::accept(&h.listener).await;
    p.register("").await;
    h.mgr.disconnect_all();
    h.mgr.drain(secs(5)).await;
    assert_eq!(p.closed().await, vec!["QUIT :Hearth"]);
    assert!(!h.mgr.has("t"));
}

#[tokio::test(flavor = "multi_thread")]
async fn drain_gives_up_after_its_deadline() {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    // Never answered, so the connection is still being made when time is up.
    let _silent = Peer::accept(&h.listener).await;
    let started = std::time::Instant::now();
    h.mgr.drain(ms(200)).await;
    assert!(started.elapsed() < secs(3), "drain overran its deadline");
    h.mgr.disconnect_all();
}
