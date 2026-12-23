//! Reconnects, backoff, keepalive and send pacing, on a paused tokio clock
//! that only moves when a test advances it.

mod common;

use common::*;
use hearth_core::irc::client::Cmd;
use hearth_core::irc::events::{Event, Status};
use std::sync::atomic::Ordering;

/// Wait for the actor to report the session ended, returning its error.
async fn disconnected(d: &Direct, nth: usize) -> Option<String> {
    let evs = wait_count(&d.events, nth, |e| is_status(e, "t", Status::Disconnected)).await;
    match &evs[nth - 1] {
        Event::Status { error, .. } => error.clone(),
        _ => unreachable!(),
    }
}

/// The connection must not come back before `delay`, and must right after.
async fn expect_retry_after(d: &Direct, delay: u64) -> Peer {
    advance(ms(delay * 1000 - 10), secs(1)).await;
    assert!(Peer::try_accept(&d.listener, ms(100)).await.is_none(), "reconnected before {delay}s");
    advance(ms(10), ms(10)).await;
    Peer::accept(&d.listener).await
}

#[tokio::test(start_paused = true)]
async fn reconnects_with_backoff_and_rejoins_channels() {
    let _clock = hold_clock();
    let d = Direct::start(
        |s| {
            s.autojoin = vec!["#a".into(), " ".into(), "#b".into()];
            s.perform = vec!["/MODE $nick +i".into()];
        },
        None,
    )
    .await;

    // Failures before registration back off exponentially: 2s, 4s, 8s.
    let mut p = Peer::accept(&d.listener).await;
    p.expect("CAP LS").await;
    drop(p);
    // Closed or reset, depending on whether our side had unread input.
    assert!(disconnected(&d, 1).await.is_some());
    let p = expect_retry_after(&d, 2).await;
    drop(p);
    disconnected(&d, 2).await;
    let p = expect_retry_after(&d, 4).await;
    drop(p);
    disconnected(&d, 3).await;
    let mut p = expect_retry_after(&d, 8).await;

    p.register("").await;
    assert_eq!(p.expect("JOIN").await, "JOIN #a,#b");
    assert_eq!(p.line().await, "MODE me +i");
    wait_event(&d.events, "connected", |e| is_status(e, "t", Status::Connected)).await;

    // Losing a registered session resets the backoff, and the channels are
    // joined again on the new link.
    p.send("ERROR :Closing link (Ping timeout)").await;
    assert!(p.closed().await.is_empty());
    assert_eq!(disconnected(&d, 4).await.as_deref(), Some("Closing link (Ping timeout)"));
    let mut p = expect_retry_after(&d, 2).await;
    p.register("").await;
    assert_eq!(p.expect("JOIN").await, "JOIN #a,#b");

    // Channels the user joined by hand are rejoined by the app, keys
    // and all; the actor must pass that through on the new link.
    d.send(&["JOIN #secret,#open hunter2"]);
    assert_eq!(p.expect("JOIN").await, "JOIN #secret,#open hunter2");

    assert_eq!(retry_delays(&d.events), vec![Some(2), Some(4), Some(8), Some(2)]);
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn backoff_is_capped_at_two_minutes() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let delays = [2, 4, 8, 16, 32, 64, 120, 120];
    for (i, delay) in delays.iter().enumerate() {
        drop(Peer::accept(&d.listener).await);
        disconnected(&d, i + 1).await;
        advance(secs(*delay), secs(*delay)).await;
    }
    let want: Vec<_> = delays.iter().map(|d| Some(*d)).collect();
    assert_eq!(retry_delays(&d.events), want);
    d.quit().await;
}

#[test]
fn jitter_only_ever_lengthens_the_backoff_by_up_to_a_quarter() {
    use hearth_core::irc::client::{backoff, backoff_secs};
    for attempt in 1..=10 {
        let base = backoff_secs(attempt) * 1000;
        assert_eq!(backoff(attempt, 0.0), ms(base));
        assert_eq!(backoff(attempt, 0.5), ms(base + base / 8));
        assert_eq!(backoff(attempt, 1.0), ms(base + base / 4));
        assert_eq!(backoff(attempt, 7.0), ms(base + base / 4), "out of range is clamped");
    }
}

#[tokio::test(start_paused = true)]
async fn jittered_retries_wait_the_backoff_and_at_most_a_quarter_more() {
    let _clock = hold_clock();
    // Several connections, as the app makes them: with jitter.
    let mut waits = Vec::new();
    for _ in 0..6 {
        let d = Direct::start_with(|_| {}, None, true).await;
        drop(Peer::accept(&d.listener).await);
        disconnected(&d, 1).await;
        // Never before the 2s of the plain backoff...
        advance(ms(1990), ms(995)).await;
        assert!(Peer::try_accept(&d.listener, ms(50)).await.is_none(), "reconnected before 2s");
        // ...and by 2.5s at the latest.
        let mut waited = 1990;
        let peer = loop {
            advance(ms(25), ms(25)).await;
            waited += 25;
            if let Some(p) = Peer::try_accept(&d.listener, ms(15)).await {
                break p;
            }
            assert!(waited <= 2515, "still not back after {waited}ms");
        };
        waits.push(waited);
        // The countdown shown is the wait, rounded up.
        assert!(matches!(retry_delays(&d.events)[0], Some(2 | 3)));
        drop(peer);
        d.quit().await;
    }
    waits.sort();
    waits.dedup();
    assert!(waits.len() > 1, "six connections all waited {waits:?}ms");
}

#[tokio::test(start_paused = true)]
async fn quit_during_backoff_stops_the_actor() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    drop(Peer::accept(&d.listener).await);
    disconnected(&d, 1).await;

    // Requests made while offline fail fast instead of waiting for a link.
    let (reply, rx) = tokio::sync::oneshot::channel();
    d.tx.send(Cmd::History { kind: hearth_core::irc::client::HistoryKind::Messages, target: "#a".into(), line: "CHATHISTORY LATEST #a * 10".into(), reply })
        .unwrap();
    assert_eq!(must("history reply", rx).await.unwrap().unwrap_err(), "not connected");
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn a_refused_login_is_not_retried_until_asked() {
    let _clock = hold_clock();
    let d = Direct::start(
        |s| {
            s.sasl = hearth_core::config::SaslMechanism::Plain;
            s.sasl_password = "pw".into();
            s.sasl_required = true;
        },
        None,
    )
    .await;
    let mut p = Peer::accept(&d.listener).await;
    p.expect("CAP LS").await;
    p.send(":srv CAP * LS :").await;
    assert_eq!(p.closed().await.last().map(String::as_str), Some("QUIT :SASL authentication required"));
    assert!(disconnected(&d, 1).await.unwrap().contains("does not offer SASL"));
    assert_eq!(retry_delays(&d.events), vec![None]);
    // However long it waits, it does not try again by itself.
    advance(secs(600), secs(30)).await;
    assert!(Peer::try_accept(&d.listener, ms(100)).await.is_none(), "retried");
    d.tx.send(Cmd::Reconnect).unwrap();
    Peer::accept(&d.listener).await;
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn manual_reconnect_skips_the_backoff() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("").await;

    d.tx.send(Cmd::Reconnect).unwrap();
    assert_eq!(p.closed().await.last().map(String::as_str), Some("QUIT :Reconnecting"));
    // No clock movement needed: a requested reconnect is immediate.
    let mut p = Peer::accept(&d.listener).await;
    p.expect("CAP LS").await;
    disconnected(&d, 1).await;
    assert_eq!(retry_delays(&d.events), vec![None]);

    // During a backoff, Reconnect cuts the wait short.
    drop(p);
    disconnected(&d, 2).await;
    d.tx.send(Cmd::Reconnect).unwrap();
    Peer::accept(&d.listener).await;
    d.quit().await;
}

/// The lag reported in the `nth` Lag event.
async fn lag(d: &Direct, nth: usize) -> u64 {
    let evs = wait_count(&d.events, nth, |e| matches!(e, Event::Lag { .. })).await;
    match &evs[nth - 1] {
        Event::Lag { ms, .. } => *ms,
        _ => unreachable!(),
    }
}

#[tokio::test(start_paused = true)]
async fn keepalive_pings_measure_lag_and_time_out() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("").await;
    d.handled("422").await;

    // A PING goes out every 30s (checked every 5s), busy link or not.
    advance(secs(25), secs(5)).await;
    p.send(":ann!a@h PRIVMSG #a :chatter").await;
    d.handled("PRIVMSG").await;
    assert!(p.try_line(ms(100)).await.is_none(), "pinged too early");
    advance(secs(5), secs(5)).await;
    assert_eq!(p.line().await, "PING :hearth");

    // Its answer gives the lag. Someone else's PONG does not.
    advance(ms(350), ms(50)).await;
    p.send(":srv PONG srv :other").await;
    p.send(":srv PONG srv :hearth").await;
    assert_eq!(lag(&d, 1).await, 350);
    p.send(":srv PONG srv :hearth").await;
    p.assert_quiet().await;
    assert_eq!(count(&d.events, |e| matches!(e, Event::Lag { .. })), 1, "an unasked PONG measures nothing");

    // The next one follows 30s after the last.
    advance(ms(24_650), secs(5)).await;
    assert!(p.try_line(ms(100)).await.is_none(), "pinged too early after PONG");
    advance(secs(5), secs(5)).await;
    assert_eq!(p.line().await, "PING :hearth");

    // Any traffic shows the link is alive, even with no PONG; it is pinged again.
    advance(secs(10), secs(5)).await;
    p.send(":ann!a@h PRIVMSG #a :still here").await;
    wait_count(&d.events, 2, |e| matches!(e, Event::Message { msg, .. } if msg.command == "PRIVMSG")).await;
    advance(secs(20), secs(5)).await;
    assert_eq!(p.line().await, "PING :hearth");

    // Silence: the link is dropped 20s after the PING, 50s after it was last heard.
    advance(secs(15), secs(5)).await;
    assert!(p.try_line(ms(100)).await.is_none(), "gave up too early");
    advance(secs(5), secs(5)).await;
    assert!(p.closed().await.is_empty());
    assert_eq!(disconnected(&d, 1).await.as_deref(), Some("ping timeout"));

    // ...and reconnects after the reset backoff.
    let mut p = expect_retry_after(&d, 2).await;
    p.expect("CAP LS").await;
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn registration_times_out() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.expect("USER").await;
    // The server keeps talking but never welcomes us.
    advance(secs(45), secs(15)).await;
    p.send(":srv NOTICE * :*** Looking up your hostname").await;
    d.handled("NOTICE").await;
    advance(secs(15), secs(15)).await;
    assert!(p.try_line(ms(100)).await.is_none(), "gave up too early");
    advance(secs(15), secs(15)).await;
    p.closed().await;
    assert_eq!(disconnected(&d, 1).await.as_deref(), Some("registration timed out"));
    assert_eq!(retry_delays(&d.events), vec![Some(2)]);
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn a_pong_is_not_held_up_by_lines_waiting_on_the_pacing() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("").await;
    d.handled("422").await;
    advance(secs(10), secs(5)).await;

    let lines: Vec<String> = (0..40).map(|i| format!("PRIVMSG #a :{i}")).collect();
    d.tx.send(Cmd::Send(lines)).unwrap();
    for i in 0..8 {
        assert_eq!(p.line().await, format!("PRIVMSG #a :{i}"));
    }
    // 32 lines are queued, 13 seconds of pacing. The PONG goes out now, with no time passing.
    p.send("PING :lag").await;
    assert_eq!(p.line().await, "PONG lag");
    assert_eq!(d.backlog.load(Ordering::Relaxed), 32);
    // The queue carries on in order afterwards.
    advance(ms(400), ms(400)).await;
    assert_eq!(p.line().await, "PRIVMSG #a :8");
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_gets_the_held_password_after_five_seconds() {
    let _clock = hold_clock();
    let d = Direct::start(|s| s.password = "serverpw".into(), None).await;
    let mut p = Peer::accept(&d.listener).await;
    assert_eq!(p.line().await, "CAP LS 302");
    advance(ms(4900), ms(700)).await;
    assert!(p.try_line(ms(50)).await.is_none(), "sent too early");
    advance(ms(200), ms(100)).await;
    assert_eq!(p.line().await, "PASS serverpw");
    assert_eq!(p.line().await, "NICK me");
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn direct_connections_are_paced() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("").await;
    d.handled("422").await;
    // Let the token bucket refill after registration.
    advance(secs(10), secs(5)).await;

    let lines: Vec<String> = (0..12).map(|i| format!("PRIVMSG #a :{i}")).collect();
    d.tx.send(Cmd::Send(lines)).unwrap();
    // A burst of eight goes out at once...
    for i in 0..8 {
        assert_eq!(p.line().await, format!("PRIVMSG #a :{i}"));
    }
    assert!(p.try_line(ms(100)).await.is_none(), "burst exceeded");
    assert_eq!(d.backlog.load(Ordering::Relaxed), 4, "lines still waiting");
    // ...then one every 400ms.
    for i in 8..12 {
        advance(ms(390), ms(390)).await;
        assert!(p.try_line(ms(50)).await.is_none(), "line {i} too early");
        advance(ms(10), ms(10)).await;
        assert_eq!(p.line().await, format!("PRIVMSG #a :{i}"));
    }
    must("backlog drained", async {
        while d.backlog.load(Ordering::Relaxed) != 0 {
            real_sleep(ms(2)).await;
        }
    })
    .await;
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn bouncer_children_are_not_paced() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, Some("7")).await;
    let mut p = Peer::accept(&d.listener).await;
    p.expect("CAP LS").await;
    p.send(":srv CAP * LS :soju.im/bouncer-networks").await;
    p.expect("CAP REQ").await;
    p.send(":srv CAP * ACK :soju.im/bouncer-networks").await;
    assert_eq!(p.line().await, "BOUNCER BIND 7");
    assert_eq!(p.line().await, "CAP END");
    p.welcome().await;

    let lines: Vec<String> = (0..30).map(|i| format!("PRIVMSG #a :{i}")).collect();
    d.tx.send(Cmd::Send(lines)).unwrap();
    // All of it arrives without the clock moving at all.
    for i in 0..30 {
        assert_eq!(p.line().await, format!("PRIVMSG #a :{i}"));
    }
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn quit_is_flushed_with_its_reason() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("").await;
    d.tx.send(Cmd::Quit(Some("see you".into()))).unwrap();
    assert_eq!(p.closed().await, vec!["QUIT :see you"]);
    must("the actor to stop", d.task).await.unwrap();
    // No reconnect was scheduled.
    real_sleep(ms(50)).await;
    assert_eq!(retry_delays(&d.events), Vec::<Option<u64>>::new());
}

#[tokio::test(start_paused = true)]
async fn a_quit_the_user_sends_does_not_reconnect() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("labeled-response").await;
    d.handled("422").await;

    // `/raw QUIT` goes out labeled; the server answers with ERROR and hangs up.
    d.send(&["@label=f1 QUIT :done for today"]);
    assert_eq!(p.expect("@label=f1").await, "@label=f1 QUIT :done for today");
    p.send("ERROR :Closing Link: me (Quit: done for today)").await;
    drop(p);
    must("the actor to stop", d.task).await.unwrap();
    advance(secs(10), secs(1)).await;
    assert!(Peer::try_accept(&d.listener, ms(100)).await.is_none(), "reconnected after QUIT");
    assert_eq!(retry_delays(&d.events), Vec::<Option<u64>>::new());
}

#[tokio::test(start_paused = true)]
async fn an_unlabeled_quit_closes_without_retrying() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("").await;
    d.handled("422").await;

    // Any spelling of QUIT stops the writer after it; that isn't a failure.
    d.send(&["quit :bye", "PRIVMSG #a :never sent"]);
    assert_eq!(p.closed().await, vec!["quit :bye"]);
    must("the actor to stop", d.task).await.unwrap();
    assert_eq!(retry_delays(&d.events), Vec::<Option<u64>>::new());
}

#[tokio::test(start_paused = true)]
async fn quit_while_connecting_gives_up_on_the_connect() {
    let _clock = hold_clock();
    // The TCP connection is made but the TLS handshake never starts, which
    // would otherwise be waited out for twenty seconds.
    let d = Direct::start(|s| s.tls = true, None).await;
    let _silent = Peer::accept(&d.listener).await;
    d.tx.send(Cmd::Quit(None)).unwrap();
    must("the actor to stop", d.task).await.unwrap();
    assert_eq!(retry_delays(&d.events), Vec::<Option<u64>>::new());
}

#[tokio::test(start_paused = true)]
async fn requests_made_while_connecting_are_answered_when_the_link_never_comes() {
    let _clock = hold_clock();
    let d = Direct::start(|s| s.tls = true, None).await;
    let silent = Peer::accept(&d.listener).await;
    let (reply, rx) = tokio::sync::oneshot::channel();
    d.tx.send(Cmd::History { kind: hearth_core::irc::client::HistoryKind::Messages, target: "#a".into(), line: "CHATHISTORY LATEST #a * 10".into(), reply })
        .unwrap();
    real_sleep(ms(50)).await;
    // The handshake fails, so the session never starts.
    drop(silent);
    assert_eq!(must("the history reply", rx).await.unwrap().unwrap_err(), "not connected");
    assert!(disconnected(&d, 1).await.is_some());
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn a_writer_stuck_on_a_full_socket_is_abandoned_without_touching_the_next_session() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut old = Peer::accept(&d.listener).await;
    old.register("").await;
    d.handled("422").await;
    advance(secs(10), secs(5)).await;

    // The server stops reading, so a few huge lines fill the socket and the writer blocks.
    let big = format!("PRIVMSG #a :{}", "x".repeat(4 * 1024 * 1024));
    d.tx.send(Cmd::Send(vec![big; 8])).unwrap();
    real_sleep(ms(300)).await;
    assert!(d.backlog.load(Ordering::Relaxed) > 0, "lines are still waiting");

    // Reconnecting waits a little for the writer, then stops it for good.
    d.tx.send(Cmd::Reconnect).unwrap();
    advance(secs(4), ms(500)).await;
    let mut fresh = Peer::accept(&d.listener).await;
    fresh.register("").await;
    wait_count(&d.events, 2, |e| matches!(e, Event::Message { msg, .. } if msg.command == "422")).await;
    must("the new session's lines to be written", async {
        while d.backlog.load(Ordering::Relaxed) != 0 {
            real_sleep(ms(2)).await;
        }
    })
    .await;

    // Whatever the old writer would have done when its socket closes, it must not count a line.
    drop(old);
    real_sleep(ms(200)).await;
    assert_eq!(d.backlog.load(Ordering::Relaxed), 0);
    d.send(&["PRIVMSG #a :one", "PRIVMSG #a :two"]);
    assert_eq!(fresh.expect("PRIVMSG").await, "PRIVMSG #a :one");
    assert_eq!(fresh.line().await, "PRIVMSG #a :two");
    must("the backlog to drain", async {
        while d.backlog.load(Ordering::Relaxed) != 0 {
            real_sleep(ms(2)).await;
        }
    })
    .await;
    d.quit().await;
}

#[tokio::test(start_paused = true)]
async fn the_link_stays_open_for_the_server_after_our_quit() {
    let _clock = hold_clock();
    let d = Direct::start(|_| {}, None).await;
    let mut p = Peer::accept(&d.listener).await;
    p.register("").await;
    d.handled("422").await;
    d.tx.send(Cmd::Quit(Some("bye".into()))).unwrap();
    assert_eq!(p.closed().await, vec!["QUIT :bye"]);
    must("the actor to stop", d.task).await.unwrap();
    // Closing our side with the server's goodbye unread would reset the connection and,
    // on Windows, lose the QUIT. Writing twice shows the socket was not reset.
    p.send(":srv ERROR :Closing Link: me (Quit: bye)").await;
    real_sleep(ms(150)).await;
    p.send(":srv NOTICE * :one more").await;
}
