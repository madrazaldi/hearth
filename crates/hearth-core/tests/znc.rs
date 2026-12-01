//! ZNC: its capabilities, and asking the playback module only for what was
//! missed.

mod common;

use common::*;
use hearth_core::irc::events::{Event, Status};
use hearth_core::irc::message::Message;
use hearth_core::store::LogEntry;

const ZNC_CAPS: &str = "server-time znc.in/batch znc.in/playback znc.in/self-message";

async fn connected() -> (Harness, Peer) {
    let h = Harness::new().await;
    h.mgr.connect(&h.server());
    let p = Peer::accept(&h.listener).await;
    (h, p)
}

#[tokio::test(flavor = "multi_thread")]
async fn znc_caps_are_requested_and_a_first_connect_plays_everything() {
    let (h, mut p) = connected().await;
    p.expect("CAP LS").await;
    p.send(&format!(":znc CAP * LS :{ZNC_CAPS}")).await;
    let req = p.expect("CAP REQ").await;
    for cap in ZNC_CAPS.split(' ') {
        assert!(req.split_once(" :").unwrap().1.split(' ').any(|c| c == cap), "{cap} missing from {req}");
    }
    p.send(&format!(":znc CAP * ACK :{ZNC_CAPS}")).await;
    p.expect("CAP END").await;
    p.welcome().await;
    assert_eq!(p.line().await, "PRIVMSG *playback :PLAY * 0.000");
    // Nothing of that reaches the log as something we said.
    h.db.flush();
    assert!(h.db.history("t", "*playback", None, 10).unwrap().is_empty());
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reconnect_asks_only_for_what_came_after_the_last_message_seen() {
    let (h, mut p) = connected().await;
    // Even with the log switched off, what this run has seen counts.
    h.db.set_logging(false);
    p.register(ZNC_CAPS).await;
    assert_eq!(p.line().await, "PRIVMSG *playback :PLAY * 0.000");
    p.send("@time=2026-01-01T00:00:05.250Z :ann!a@h PRIVMSG #a :newest").await;
    p.send("@time=2026-01-01T00:00:01.000Z :bob!b@h PRIVMSG #a :played back out of order").await;
    // A time far in the future would hide everything until then.
    p.send("@time=2099-01-01T00:00:00.000Z :cat!c@h PRIVMSG #a :from the future").await;
    h.event(|m| m.param(1) == "from the future").await;

    h.mgr.reconnect("t");
    let mut p = Peer::accept(&h.listener).await;
    p.register(ZNC_CAPS).await;
    assert_eq!(p.line().await, "PRIVMSG *playback :PLAY * 1767225605.251");
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_start_takes_the_last_seen_time_from_the_log() {
    let (h, mut p) = connected().await;
    let old = Message::parse("@time=2026-01-01T00:00:05.250Z :ann!a@h PRIVMSG #a :from an earlier run").unwrap();
    h.db.log(LogEntry { network: "t".into(), target: "#a".into(), msg: old });
    let elsewhere = Message::parse("@time=2026-03-01T00:00:00.000Z :ann!a@h PRIVMSG #a :another network").unwrap();
    h.db.log(LogEntry { network: "u".into(), target: "#a".into(), msg: elsewhere });
    let future = Message::parse("@time=2099-01-01T00:00:00.000Z :ann!a@h PRIVMSG #a :misdated").unwrap();
    h.db.log(LogEntry { network: "t".into(), target: "#a".into(), msg: future });
    p.register(ZNC_CAPS).await;
    assert_eq!(p.line().await, "PRIVMSG *playback :PLAY * 1767225605.251");
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_playback_module_nothing_is_asked_for() {
    let (h, mut p) = connected().await;
    p.register("server-time znc.in/self-message").await;
    wait_event(&h.events, "connected", |e| is_status(e, "t", Status::Connected)).await;
    h.event(|m| m.command == "422").await;
    p.assert_quiet().await;

    // A message of our own from another client is logged under who it was sent to.
    p.send("@time=2026-01-01T00:00:05.250Z :me!u@h PRIVMSG ann :sent from my phone").await;
    h.event(|m| m.command == "PRIVMSG").await;
    h.db.flush();
    assert_eq!(h.db.history("t", "ann", None, 10).unwrap().len(), 1);
    assert_eq!(count(&h.events, |e| matches!(e, Event::Message { msg, .. } if msg.param(0) == "*playback")), 0);
    h.mgr.disconnect_all();
}
