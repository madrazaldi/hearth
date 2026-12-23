//! How a buffer's lines get there: from last time and the local log at once,
//! then from the server, against a backend that answers as the real ones do.

use crate::effect::{Effect, Reply};
use crate::history::HistMode;
use crate::irc::{iso_time, msg_time, parse_time};
use crate::testing::*;
use crate::types::{ConnStatus, IrcEvent, IrcMessage, LineType, SavedBuffer, SavedSession, ServerConfig, SessionInfo};
use crate::{App, BufId, BufferKind};
use std::collections::BTreeMap;

const NET: &str = "s/1";
const CAPS: [&str; 6] = ["batch", "draft/chathistory", "draft/read-marker", "echo-message", "message-tags", "server-time"];

/// Seconds before [`NOW`].
fn ago(s: i64) -> i64 {
    NOW - s * 1000
}

fn msg(time: i64, target: &str, text: &str) -> IrcMessage {
    parse(&format!("@time={} :ann!a@h PRIVMSG {target} :{text}", iso_time(time)))
}

fn time_of(m: &IrcMessage) -> i64 {
    msg_time(&m.tags, 0)
}

/// What the server and the local log hold, each buffer's messages oldest first.
#[derive(Default)]
struct Backend {
    server: BTreeMap<String, Vec<IrcMessage>>,
    log: BTreeMap<String, Vec<IrcMessage>>,
    /// Every history request, in the order it was sent.
    asked: Vec<String>,
    /// BEFORE includes the time it is given, as on servers that round it.
    inclusive: bool,
    /// Sent along with every page of the newest lines, on top of the limit.
    context: Vec<IrcMessage>,
}

impl Backend {
    /// The server has a message each second from `from` to `to` seconds ago; the log has those `logged` picks.
    fn fill(&mut self, target: &str, from: i64, to: i64, logged: impl Fn(i64) -> bool) {
        let all: Vec<(i64, IrcMessage)> = (to..=from).rev().map(|s| (s, msg(ago(s), target, &format!("{target} {s}")))).collect();
        self.log.insert(target.into(), all.iter().filter(|(s, _)| logged(*s)).map(|(_, m)| m.clone()).collect());
        self.server.insert(target.into(), all.into_iter().map(|(_, m)| m).collect());
    }

    fn history(&self, line: &str) -> Vec<IrcMessage> {
        let p: Vec<&str> = line.split(' ').collect();
        let at = |s: &str| s.strip_prefix("timestamp=").and_then(parse_time);
        let all = self.server.get(p[2]).cloned().unwrap_or_default();
        let limit: usize = p.last().unwrap().parse().unwrap();
        let newest = |v: Vec<IrcMessage>| v[v.len().saturating_sub(limit)..].to_vec();
        let between = |a: i64, b: i64| all.iter().filter(|m| time_of(m) > a && time_of(m) < b).cloned().collect::<Vec<_>>();
        match p[1] {
            "LATEST" => self.context.iter().cloned().chain(newest(between(at(p[3]).unwrap_or(i64::MIN), i64::MAX))).collect(),
            "BEFORE" => newest(between(i64::MIN, at(p[3]).unwrap() + i64::from(self.inclusive))),
            "BETWEEN" => {
                let (a, b) = (at(p[3]).unwrap(), at(p[4]).unwrap());
                if a > b {
                    newest(between(b, a))
                } else {
                    between(a, b).into_iter().take(limit).collect()
                }
            }
            // The newest time of each conversation.
            "TARGETS" => self.server.iter().filter_map(|(t, m)| Some(parse(&format!("CHATHISTORY TARGETS {t} {}", iso_time(time_of(m.last()?)))))).collect(),
            other => panic!("unexpected {other}"),
        }
    }

    fn local(&self, target: &str, before: Option<i64>, limit: usize) -> Vec<IrcMessage> {
        let v: Vec<IrcMessage> = self.log.get(target).into_iter().flatten().filter(|m| before.is_none_or(|b| time_of(m) < b)).cloned().collect();
        v[v.len().saturating_sub(limit)..].to_vec()
    }

    /// Answer the requests that are waiting; false if none were.
    fn answer(&mut self, app: &mut App, server: bool) -> bool {
        let mut any = false;
        for e in requests(app) {
            match e {
                Effect::LocalHistory { req, target, before, after: None, limit, .. } => {
                    app.resolve(req, Ok(Reply::Messages(self.local(&target, before, limit))));
                }
                Effect::History { req, line, .. } if server => {
                    let r = self.history(&line);
                    self.asked.push(line);
                    app.resolve(req, Ok(Reply::Messages(r)));
                }
                // Left waiting, as while the network is slow.
                e @ Effect::History { .. } => {
                    app.env().emit(e);
                    continue;
                }
                Effect::LoadBuffers { req, .. } => app.resolve(req, Ok(Reply::Buffers(Vec::new()))),
                other => panic!("unexpected {other:?}"),
            }
            any = true;
        }
        any
    }

    fn settle(&mut self, app: &mut App) {
        for _ in 0..200 {
            if !self.answer(app, true) {
                return;
            }
        }
        panic!("the requests never end: {:?}", self.asked.last());
    }

    /// Only the disk answers.
    fn disk(&mut self, app: &mut App) {
        while self.answer(app, false) {}
    }

    fn take_asked(&mut self) -> Vec<String> {
        std::mem::take(&mut self.asked)
    }
}

fn saved(name: &str, read: i64) -> SavedBuffer {
    SavedBuffer { name: name.into(), kind: if name.starts_with('#') { "channel" } else { "query" }.into(), key: String::new(), read }
}

fn session(network: &str, netid: Option<&str>, name: &str, caps: &[&str], buffers: Vec<SavedBuffer>) -> SavedSession {
    let isupport = [("CASEMAPPING", "ascii"), ("CHANTYPES", "#"), ("PREFIX", "(ov)@+"), ("CHATHISTORY", "1000")];
    SavedSession {
        network: network.into(),
        server: "s".into(),
        netid: netid.map(String::from),
        name: name.into(),
        info: SessionInfo {
            nick: "me".into(),
            caps: caps.iter().map(|c| c.to_string()).collect(),
            isupport: isupport.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        },
        buffers,
    }
}

/// The app just started, with a bouncer whose one network had `buffers` open, `open` on screen.
fn started(buffers: Vec<SavedBuffer>, open: &str) -> App {
    let mut app = new_app();
    let server = ServerConfig { id: "s".into(), name: "Bouncer".into(), host: "b.example".into(), nick: "me".into(), autoconnect: true, ..Default::default() };
    app.init(hearth_core::config::Config { servers: vec![server], ..Default::default() }, Some(format!("s|1|{open}")));
    let req = requests(&mut app).into_iter().find_map(|e| e.req()).expect("asks how things were");
    let control = ["batch", "soju.im/bouncer-networks"];
    app.resolve(req, Ok(Reply::Sessions(vec![session("s", None, "", &control, Vec::new()), session(NET, Some("1"), "Libera", &CAPS, buffers)])));
    app
}

/// The network connects and joins `channels`, in that order.
fn connected(app: &mut App, channels: &[&str]) {
    registered(app);
    let joins: Vec<String> = channels.iter().map(|c| format!(":me!u@h JOIN {c}")).collect();
    feed_on(app, NET, &joins.iter().map(String::as_str).collect::<Vec<_>>());
}

fn registered(app: &mut App) {
    let conn = NET.to_string();
    let isupport = session("", None, "", &[], Vec::new()).info.isupport;
    app.handle_events(&[
        IrcEvent::ConnAdded { conn: "s".into(), server: "s".into(), parent: None, netid: None },
        IrcEvent::ConnAdded { conn: conn.clone(), server: "s".into(), parent: Some("s".into()), netid: Some("1".into()) },
        IrcEvent::Registered { conn: conn.clone(), nick: "me".into(), caps: CAPS.iter().map(|c| c.to_string()).collect(), cap_values: BTreeMap::new() },
        IrcEvent::Isupport { conn: conn.clone(), isupport },
        IrcEvent::Status { conn, status: ConnStatus::Connected, error: None, retry_in: None },
    ]);
}

fn id(name: &str) -> BufId {
    BufId::new(NET, name)
}

fn lines(app: &App, name: &str) -> Vec<String> {
    app.buffer(&id(name)).unwrap().lines().iter().map(|l| l.text.clone()).collect()
}

fn range(name: &str, from: i64, to: i64) -> Vec<String> {
    (to..=from).rev().map(|s| format!("{name} {s}")).collect()
}

// ── After a restart ───────────────────────────────────────────

#[test]
fn a_restart_shows_everything_before_the_network_answers() {
    let mut app = started(vec![saved("#a", ago(50)), saved("#b", ago(45)), saved("bob", ago(41))], "#b");
    let mut be = Backend::default();
    for t in ["#a", "#b", "bob"] {
        be.fill(t, 140, 0, |s| s >= 40);
    }
    be.disk(&mut app);
    assert!(be.asked.is_empty());

    assert_eq!(app.active(), Some(&id("#b")));
    assert_eq!(lines(&app, "#b"), range("#b", 140, 40));
    assert_eq!(app.conn(NET).unwrap().name(), "Libera");
    assert_eq!(app.ordered_conn_ids(), ["s", NET]);
    // Unread counts go by the markers kept from last time.
    assert_eq!((app.summary(&id("#a")).unread, app.summary(&id("bob")).unread), (10, 1));
    // The open buffer says where reading stopped.
    assert_eq!(app.buffer(&id("#b")).unwrap().divider, ago(45));
    // Nothing hints at the channels being left, as they are about to be joined.
    assert!(app.buffer(&id("#a")).unwrap().is_in());
    assert_eq!(app.composer_placeholder(&id("#b")), "Message #b");
}

#[test]
fn the_open_buffer_catches_up_first_and_the_rest_with_one_request_each() {
    let mut app = started(["#a", "#b", "#c"].map(|n| saved(n, ago(40))).to_vec(), "#c");
    let mut be = Backend::default();
    for t in ["#a", "#b", "#c"] {
        be.fill(t, 140, 0, |s| s >= 40);
    }
    be.disk(&mut app);
    connected(&mut app, &["#a", "#b", "#c"]);
    be.settle(&mut app);
    let asked = be.take_asked();
    let since = iso_time(ago(41));
    assert_eq!(asked[0], format!("CHATHISTORY LATEST #c timestamp={since} 100"));
    assert!(asked.contains(&format!("CHATHISTORY LATEST #a timestamp={since} 1000")), "{asked:?}");
    // Those, TARGETS, and one to confirm what the log had of the open buffer.
    assert_eq!(asked.len(), 5, "{asked:?}");
    assert_eq!(asked.iter().filter(|l| l.contains(" #c ")).count(), 2);
    for t in ["#a", "#b", "#c"] {
        assert_eq!(lines(&app, t), range(t, 140, 0));
    }
    assert_eq!(app.summary(&id("#a")).unread, 40);
    assert!(app.buffer(&id("#c")).unwrap().gaps.is_empty());
}

#[test]
fn on_a_direct_server_the_open_channel_goes_first_too() {
    let mut app = new_app();
    let mut be = Backend::default();
    let join = |app: &mut App| {
        connect(app, &CAPS, &[("CHATHISTORY", "1000")]);
        feed(app, &["#a", "#b", "#c"].map(|c| format!(":me!u@h JOIN {c}")).each_ref().map(String::as_str));
    };
    join(&mut app);
    app.open(&BufId::new(CONN, "#c"));
    be.settle(&mut app);
    be.take_asked();
    app.handle_events(&[IrcEvent::Status { conn: CONN.into(), status: ConnStatus::Disconnected, error: Some("gone".into()), retry_in: Some(2) }]);
    join(&mut app);
    be.settle(&mut app);
    let order: Vec<String> = be.take_asked().iter().filter(|l| l.contains("LATEST")).map(|l| l.split(' ').nth(2).unwrap().into()).collect();
    assert_eq!(order, ["#c", "#a", "#b"]);
}

#[test]
fn holes_in_the_log_are_filled_once_the_buffer_is_looked_at() {
    let mut app = started(vec![saved("#a", 0), saved("#b", 0)], "#a");
    let mut be = Backend::default();
    // Hearth was not running for part of it.
    for t in ["#a", "#b"] {
        be.fill(t, 900, 0, |s| s > 600 || (40..100).contains(&s));
    }
    be.disk(&mut app);
    assert_eq!(lines(&app, "#a").len(), 200);
    connected(&mut app, &["#a", "#b"]);
    be.settle(&mut app);
    let first = |app: &App, t: &str| lines(app, t)[0].rsplit(' ').next().unwrap().parse::<i64>().unwrap();
    assert_eq!(lines(&app, "#a"), range("#a", first(&app, "#a"), 0), "no hole anywhere in what is shown");
    assert!(first(&app, "#a") > 600);
    be.take_asked();
    assert_ne!(lines(&app, "#b").len() as i64, first(&app, "#b") + 1, "nobody looks at it, so nothing is spent on it");
    app.open(&id("#b"));
    be.settle(&mut app);
    assert_eq!(lines(&app, "#b"), range("#b", first(&app, "#b"), 0));
}

#[test]
fn scrolling_up_reads_the_log_at_once_and_ends_with_everything_there_is() {
    let mut app = started(vec![saved("#a", 0)], "#a");
    let mut be = Backend::default();
    be.fill("#a", 2500, 0, |s| s >= 40 && s % 7 != 0 && s < 2000);
    // The server has forgotten the oldest lines, which the log still has.
    be.log.get_mut("#a").unwrap().insert(0, msg(ago(9000), "#a", "ancient"));
    be.disk(&mut app);
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    for _ in 0..40 {
        let had = lines(&app, "#a").len();
        app.fetch_history(&id("#a"), HistMode::Before);
        be.disk(&mut app);
        let log_left = be.log["#a"].iter().any(|m| time_of(m) < app.buffer(&id("#a")).unwrap().lines()[0].time);
        assert!(lines(&app, "#a").len() > had || !log_left, "the log answers by itself");
        be.settle(&mut app);
        if app.buffer(&id("#a")).unwrap().history == crate::buffer::HistoryState::Done {
            break;
        }
    }
    let mut want = vec!["ancient".to_string()];
    want.extend(range("#a", 2500, 0));
    assert_eq!(lines(&app, "#a"), want);
}

#[test]
fn far_more_missed_than_fits_a_page_shows_the_newest_first_and_counts_the_rest() {
    let mut app = started(vec![saved("#a", ago(3000)), saved("#b", ago(3000))], "#a");
    let mut be = Backend::default();
    for t in ["#a", "#b"] {
        be.fill(t, 3100, 0, |s| s >= 3000);
    }
    be.disk(&mut app);
    connected(&mut app, &["#a", "#b"]);
    // One round trip in, the newest lines are there, and a gap says what isn't.
    be.answer(&mut app, true);
    assert_eq!(lines(&app, "#a").last().unwrap(), "#a 0");
    let gaps: Vec<_> = app.buffer(&id("#a")).unwrap().gaps.iter().map(|g| (g.after, g.before)).collect();
    assert_eq!(gaps, [(ago(3000), ago(99))]);
    be.settle(&mut app);
    for t in ["#a", "#b"] {
        assert!(app.buffer(&id(t)).unwrap().gaps.is_empty());
        assert_eq!(lines(&app, t), range(t, 3100, 0));
    }
    assert_eq!(app.summary(&id("#b")).unread, 3000);
}

#[test]
fn an_endless_backlog_is_left_as_a_gap_after_a_bound() {
    let mut app = started(vec![saved("#a", ago(15_000))], "#a");
    let mut be = Backend::default();
    be.fill("#a", 15_100, 0, |s| s >= 15_000);
    be.disk(&mut app);
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    assert_eq!(be.asked.iter().filter(|l| l.contains("BETWEEN")).count(), 10);
    let b = app.buffer(&id("#a")).unwrap();
    assert_eq!(b.gaps.len(), 1);
    assert_eq!(b.gaps[0].after, ago(15_000));
}

#[test]
fn channels_the_bouncer_left_meanwhile_go_and_the_others_stay_if_the_network_is_down() {
    for up in [true, false] {
        let mut app = started(vec![saved("#a", 0), saved("#gone", 0), saved("bob", 0)], "#a");
        let mut be = Backend::default();
        be.disk(&mut app);
        connected(&mut app, if up { &["#a"] } else { &[] });
        assert!(sent(&mut app).contains(&"PING hearth-joined".to_string()));
        be.settle(&mut app);
        feed_on(&mut app, NET, &[":b PONG b hearth-joined"]);
        let gone = app.buffer(&id("#gone"));
        assert_eq!(gone.is_none(), up);
        assert!(gone.is_none_or(|b| !b.is_in()));
        assert!(app.buffer(&id("bob")).is_some(), "conversations are not joined");
        // What is saved for next time follows.
        advance(&mut app, 6000);
        let names = effects(&mut app).into_iter().rev().find_map(|e| match e {
            Effect::SaveBuffers { conn, buffers } if conn == NET => Some(buffers.into_iter().map(|b| b.name).collect::<Vec<_>>()),
            _ => None,
        });
        if up {
            assert_eq!(names.unwrap(), ["#a", "bob"]);
        } else {
            assert!(names.is_none_or(|n| n.contains(&"#gone".to_string())));
        }
    }
}

#[test]
fn only_conversations_that_went_on_are_fetched() {
    let mut app = started(vec![saved("#a", 0), saved("ann", 0), saved("bob", 0)], "#a");
    let mut be = Backend::default();
    be.fill("#a", 10, 0, |_| true);
    be.fill("ann", 140, 0, |s| s >= 40);
    be.fill("bob", 140, 40, |_| true);
    // Someone new wrote.
    be.fill("cat", 5, 0, |_| false);
    be.disk(&mut app);
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    let asked = be.take_asked();
    let about = |t: &str| asked.iter().filter(|l| l.contains(&format!(" {t} "))).count();
    assert_eq!((about("ann"), about("bob"), about("cat")), (1, 0, 1), "{asked:?}");
    assert_eq!(lines(&app, "ann"), range("ann", 140, 0));
    assert_eq!(lines(&app, "cat"), range("cat", 5, 0));
}

#[test]
fn reading_on_another_device_moves_the_new_divider() {
    let mut app = started(vec![saved("#a", ago(60))], "#a");
    let mut be = Backend::default();
    be.fill("#a", 140, 0, |s| s >= 40);
    be.disk(&mut app);
    assert_eq!(app.buffer(&id("#a")).unwrap().divider, ago(60));
    connected(&mut app, &["#a"]);
    feed_on(&mut app, NET, &[&format!("MARKREAD #a timestamp={}", iso_time(ago(20)))]);
    be.settle(&mut app);
    assert_eq!(app.buffer(&id("#a")).unwrap().divider, ago(20));
}

#[test]
fn a_marker_that_moved_while_offline_is_sent_once_connected() {
    let mut app = started(vec![saved("#a", ago(60))], "#a");
    let mut be = Backend::default();
    be.fill("#a", 140, 40, |_| true);
    be.disk(&mut app);
    app.mark_seen(&id("#a"));
    advance(&mut app, 500);
    assert!(sent(&mut app).iter().all(|l| !l.starts_with("MARKREAD")), "the server would refuse it");
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    advance(&mut app, 2500);
    assert!(sent(&mut app).contains(&format!("MARKREAD #a timestamp={}", iso_time(ago(40)))));
}

#[test]
fn a_message_typed_too_early_stays_in_the_box() {
    let mut app = started(vec![saved("#a", 0)], "#a");
    let mut be = Backend::default();
    be.disk(&mut app);
    app.composer_edit(&id("#a"), "hello", 5);
    assert!(!app.composer_submit(&id("#a")));
    assert_eq!(app.buffer(&id("#a")).unwrap().composer.text, "hello");
    assert!(app.toast_texts().last().unwrap().contains("not connected to Libera"));
    registered(&mut app);
    assert!(!app.composer_submit(&id("#a")), "connected, but not in the channel yet");
    feed_on(&mut app, NET, &[":me!u@h JOIN #a"]);
    assert!(app.composer_submit(&id("#a")));
    assert!(sent(&mut app).contains(&"PRIVMSG #a :hello".to_string()));
}

#[test]
fn a_server_that_is_only_connected_by_hand_is_restored_when_it_is() {
    let mut app = new_app();
    let server = ServerConfig { id: "s".into(), host: "b.example".into(), nick: "me".into(), autoconnect: false, ..Default::default() };
    app.init(hearth_core::config::Config { servers: vec![server], ..Default::default() }, None);
    let req = requests(&mut app).into_iter().find_map(|e| e.req()).unwrap();
    app.resolve(req, Ok(Reply::Sessions(vec![session("s", None, "", &CAPS, vec![saved("#a", ago(1))])])));
    assert!(app.conn("s").is_none());
    app.handle_events(&[IrcEvent::ConnAdded { conn: "s".into(), server: "s".into(), parent: None, netid: None }]);
    let b = app.buffer(&BufId::new("s", "#a")).expect("back with its buffers");
    assert_eq!((b.kind, b.want_joined, b.read_marker), (BufferKind::Channel, true, ago(1)));
}

#[test]
fn the_first_run_moves_from_the_bouncers_log_to_a_channel() {
    let mut app = new_app();
    let server = ServerConfig { id: "s".into(), host: "b.example".into(), nick: "me".into(), autoconnect: true, ..Default::default() };
    app.init(hearth_core::config::Config { servers: vec![server], ..Default::default() }, None);
    let req = requests(&mut app).into_iter().find_map(|e| e.req()).unwrap();
    app.resolve(req, Ok(Reply::Sessions(Vec::new())));
    let up = |conn: &str, parent: Option<&str>, caps: &[&str]| {
        vec![
            IrcEvent::ConnAdded { conn: conn.into(), server: "s".into(), parent: parent.map(String::from), netid: parent.map(|_| "1".into()) },
            IrcEvent::Registered { conn: conn.into(), nick: "me".into(), caps: caps.iter().map(|c| c.to_string()).collect(), cap_values: BTreeMap::new() },
            IrcEvent::Status { conn: conn.into(), status: ConnStatus::Connected, error: None, retry_in: None },
        ]
    };
    app.handle_events(&up("s", None, &["soju.im/bouncer-networks"]));
    assert_eq!(app.active(), Some(&BufId::server("s")));
    app.handle_events(&up(NET, Some("s"), &CAPS));
    feed_on(&mut app, NET, &[":me!u@h JOIN #a", ":me!u@h JOIN #b"]);
    assert_eq!(app.active(), Some(&id("#a")));
    // But not once the user has gone there themselves.
    app.open(&BufId::server("s"));
    feed_on(&mut app, NET, &[":me!u@h JOIN #c"]);
    assert_eq!(app.active(), Some(&BufId::server("s")));
}

// ── While running ─────────────────────────────────────────────

fn running(target: &str) -> (App, Backend) {
    let mut be = Backend::default();
    be.fill(target, 140, 40, |_| true);
    running_on(target, be)
}

fn running_on(target: &str, mut be: Backend) -> (App, Backend) {
    let mut app = started(vec![saved(target, 0)], target);
    be.disk(&mut app);
    connected(&mut app, &[target]);
    be.settle(&mut app);
    be.take_asked();
    (app, be)
}

fn dropped(app: &mut App) {
    app.handle_events(&[IrcEvent::Status { conn: NET.into(), status: ConnStatus::Disconnected, error: Some("gone".into()), retry_in: Some(2) }]);
}

#[test]
fn a_line_that_arrives_before_the_answer_hides_nothing_that_was_missed() {
    let (mut app, mut be) = running("#a");
    dropped(&mut app);
    be.fill("#a", 140, 0, |_| true);
    // The live line is in the same burst as the JOIN, and newer than all that was missed.
    registered(&mut app);
    feed_on(&mut app, NET, &[":me!u@h JOIN #a", &format!("@time={} :ann!a@h PRIVMSG #a :#a 0", iso_time(ago(0)))]);
    be.settle(&mut app);
    assert_eq!(lines(&app, "#a"), range("#a", 140, 0));
}

#[test]
fn a_catch_up_the_link_dropped_on_starts_over_where_it_was() {
    let (mut app, mut be) = running("#a");
    dropped(&mut app);
    be.fill("#a", 140, 0, |_| true);
    connected(&mut app, &["#a"]);
    let lost: Vec<_> = requests(&mut app).into_iter().filter(|e| matches!(e, Effect::History { .. })).collect();
    // One line gets through live, then the link drops with the answer still out.
    feed_on(&mut app, NET, &[&format!("@time={} :ann!a@h PRIVMSG #a :#a 0", iso_time(ago(0)))]);
    dropped(&mut app);
    for e in lost {
        app.resolve(e.req().unwrap(), Err("disconnected".into()));
    }
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    assert_eq!(lines(&app, "#a"), range("#a", 140, 0));
}

#[test]
fn a_bouncers_text_log_with_whole_seconds_loses_and_repeats_nothing() {
    let (mut app, mut be) = running("#a");
    // Live to the millisecond; one more in the same second is missed.
    feed_on(&mut app, NET, &[&format!("@time={} :ann!a@h PRIVMSG #a :seen", iso_time(ago(9) + 300))]);
    dropped(&mut app);
    let log = be.server.get_mut("#a").unwrap();
    log.push(msg(ago(9), "#a", "seen"));
    log.push(msg(ago(9), "#a", "missed"));
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    let got = lines(&app, "#a");
    for text in ["seen", "missed"] {
        assert_eq!(got.iter().filter(|l| *l == text).count(), 1, "{text}: {:?}", &got[got.len() - 4..]);
    }
}

#[test]
fn ignored_lines_and_reactions_do_not_end_a_catch_up_early() {
    let mut app = started(vec![saved("#a", 0)], "#a");
    let mut be = Backend::default();
    be.fill("#a", 1140, 1000, |_| true);
    app.settings.ignores.push("troll!*@*".into());
    be.disk(&mut app);
    // More than a page of nothing to show lies on top of what was said.
    let log = be.server.get_mut("#a").unwrap();
    log.push(msg(ago(900), "#a", "hidden below"));
    log.extend((0..300).rev().map(|s| parse(&format!("@time={} :troll!t@h PRIVMSG #a :spam", iso_time(ago(s))))));
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    assert_eq!(lines(&app, "#a").last().unwrap(), "hidden below");
}

#[test]
fn context_sent_along_with_a_page_does_not_mark_where_it_starts() {
    let mut be = Backend::default();
    be.fill("#a", 1140, 1040, |_| true);
    let (mut app, mut be) = running_on("#a", be);
    dropped(&mut app);
    be.fill("#a", 1140, 0, |s| s >= 1040);
    // A reaction to something old, before a full page of what was missed.
    be.context = vec![parse(&format!("@time={};draft/chathistory-context=x;+draft/react=👍;+draft/reply=m1 :bob!b@h TAGMSG #a", iso_time(ago(5000))))];
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    assert_eq!(lines(&app, "#a"), range("#a", 1140, 0));
    assert!(app.buffer(&id("#a")).unwrap().gaps.is_empty());
}

/// Before the last hundred lines, five hundred within one instant, and one before those.
fn with_a_burst() -> Backend {
    let mut be = Backend::default();
    be.fill("#a", 140, 40, |_| true);
    let old = [msg(ago(300), "#a", "the start")].into_iter().chain((0..500).map(|i| msg(ago(200), "#a", &format!("burst {i}"))));
    be.server.get_mut("#a").unwrap().splice(0..0, old);
    be
}

#[test]
fn a_page_of_one_instant_is_not_asked_for_forever() {
    let (mut app, mut be) = running_on("#a", with_a_burst());
    for _ in 0..6 {
        app.fetch_history(&id("#a"), HistMode::Before);
        be.settle(&mut app);
    }
    assert!(be.asked.len() < 12, "{:?}", be.asked);
    assert_eq!(app.buffer(&id("#a")).unwrap().history, crate::buffer::HistoryState::Done);
    assert_eq!(lines(&app, "#a")[0], "the start");
}

#[test]
fn a_server_that_repeats_the_line_asked_from_is_not_asked_forever() {
    let (mut app, mut be) = running_on("#a", Backend { inclusive: true, ..with_a_burst() });
    for _ in 0..6 {
        app.fetch_history(&id("#a"), HistMode::Before);
        be.settle(&mut app);
    }
    assert!(be.asked.len() < 12, "{:?}", be.asked);
    assert_eq!(lines(&app, "#a")[0], "the start");
}

#[test]
fn a_jump_far_back_does_not_load_all_that_lies_between() {
    let mut app = started(vec![saved("#a", 0)], "#a");
    let mut be = Backend::default();
    be.fill("#a", 50_000, 0, |s| (40..240).contains(&s));
    be.disk(&mut app);
    connected(&mut app, &["#a"]);
    be.settle(&mut app);
    app.jump_to(&id("#a"), ago(49_000), None);
    for e in requests(&mut app) {
        if let Effect::History { req, line, .. } = e {
            assert!(line.contains("AROUND"), "{line}");
            app.resolve(req, Ok(Reply::Messages((48_950..=49_050).rev().map(|s| msg(ago(s), "#a", &format!("#a {s}"))).collect())));
        }
    }
    be.take_asked();
    be.settle(&mut app);
    assert!(be.take_asked().is_empty(), "the gap is loaded when scrolled to");
    // Scrolling up from there goes on from there.
    app.fetch_history(&id("#a"), HistMode::Before);
    be.settle(&mut app);
    assert_eq!(be.take_asked(), [format!("CHATHISTORY BEFORE #a timestamp={} 100", iso_time(ago(49_050)))]);
    assert_eq!(lines(&app, "#a")[0], "#a 49150");
    assert_eq!(app.buffer(&id("#a")).unwrap().gaps.len(), 1);
}

#[test]
fn clearing_a_buffer_keeps_it_clear() {
    let (mut app, mut be) = running("#a");
    app.run_input(&id("#a"), "/clear", None);
    app.fetch_history(&id("#a"), HistMode::Before);
    feed_on(&mut app, NET, &[":ann!a@h PRIVMSG #a :after"]);
    app.open(&BufId::server(NET));
    app.open(&id("#a"));
    be.settle(&mut app);
    assert_eq!(lines(&app, "#a"), ["after"]);
}

#[test]
fn quits_and_nick_changes_are_logged_where_they_were_shown() {
    let (mut app, _) = running("#a");
    feed_on(&mut app, NET, &[":srv 353 me = #a :me ann bob", ":srv 366 me #a :End", ":me!u@h JOIN #b", ":srv 353 me = #b :me ann", ":srv 366 me #b :End"]);
    effects(&mut app);
    feed_on(&mut app, NET, &[":ann!a@h NICK anna", ":anna!a@h QUIT :bye", ":nobody!n@h QUIT :unseen"]);
    let logged: Vec<_> = effects(&mut app)
        .into_iter()
        .filter_map(|e| match e {
            Effect::LogEvent { conn, targets, msg } => Some((conn, targets.join(","), msg.command)),
            _ => None,
        })
        .collect();
    assert_eq!(logged, [(NET.into(), "#a,#b".into(), "NICK".to_string()), (NET.into(), "#a,#b".into(), "QUIT".into())]);
}

#[test]
fn lines_from_the_log_get_their_senders_prefix_once_the_names_are_in() {
    let mut app = started(vec![saved("#a", 0)], "#a");
    let mut be = Backend::default();
    be.fill("#a", 10, 0, |_| true);
    be.disk(&mut app);
    connected(&mut app, &["#a"]);
    let prefix = |app: &App| app.buffer(&id("#a")).unwrap().lines()[0].prefix.clone();
    assert_eq!(prefix(&app), None);
    feed_on(&mut app, NET, &[":srv 353 me = #a :me @ann", ":srv 366 me #a :End"]);
    assert_eq!(prefix(&app).as_deref(), Some("@"));
}

#[test]
fn buffers_follow_a_changed_casemapping() {
    let mut app = started(vec![saved("#a[1]", 0)], "#a[1]");
    assert_eq!(app.active(), Some(&id("#a[1]")));
    app.handle_events(&[IrcEvent::Isupport { conn: NET.into(), isupport: BTreeMap::from([("CASEMAPPING".into(), "rfc1459".into())]) }]);
    assert_eq!(app.active(), Some(&id("#a{1}")));
    assert!(app.active_buffer().is_some());
    assert_eq!(app.active_buffer().unwrap().lines().iter().filter(|l| l.kind == LineType::Error).count(), 0);
}
