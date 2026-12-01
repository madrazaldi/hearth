//! The hot paths on a busy channel (5k members, 10k lines), a long channel
//! list and a page of search hits: what they return, and that the caches hold.
//!
//! The timings are printed, not asserted:
//! `cargo test -p hearth-model --release perf -- --ignored --nocapture --test-threads 1`.

use crate::buffer::{collate, MAX_LINES, TRIM_TO};
use crate::conn::{ChannelInfo, ChannelList};
use crate::irc::iso_time;
use crate::panels::ChannelSort;
use crate::testing::*;
use crate::types::{ConnStatus, IrcEvent, IrcMessage, Line, LineType, SearchHit, ServerConfig, Source};
use crate::App;
use std::time::{Duration, Instant};

const MEMBERS: usize = 5000;
const LINES: usize = 10_000;

fn nick(i: usize) -> String {
    // Mixed case and punctuation, so the ordering has work to do.
    match i % 3 {
        0 => format!("User{i}"),
        1 => format!("user_{i}"),
        _ => format!("[{i}]guest"),
    }
}

/// `#big` with `members` people and `lines` messages, open.
fn big(members: usize, lines: usize) -> App {
    let mut app = new_app();
    connect(&mut app, &["server-time", "message-tags"], &[]);
    app.servers.push(ServerConfig { id: CONN.into(), name: "Test".into(), ..Default::default() });
    let mut raw = vec![":me!u@h JOIN #big".to_string()];
    for chunk in (0..members).collect::<Vec<_>>().chunks(40) {
        let names: Vec<String> = chunk.iter().map(|&i| format!("{}{}", ["@", "+", "", "", ""][i % 5], nick(i))).collect();
        raw.push(format!(":srv 353 me = #big :{}", names.join(" ")));
    }
    raw.push(":srv 366 me #big :End".into());
    for i in 0..lines {
        let n = nick(i % members.max(1));
        let reply = if i % 7 == 3 { format!(";+draft/reply=m{}", i - 1) } else { String::new() };
        raw.push(format!("@msgid=m{i};time={}{reply} :{n}!u@h PRIVMSG #big :line {i} about the deploy", iso_time(NOW - ((lines - i) as i64) * 1000)));
    }
    let refs: Vec<&str> = raw.iter().map(String::as_str).collect();
    feed(&mut app, &refs);
    app.open(&id_of(&app, "#big"));
    sent(&mut app);
    app
}

fn per(n: u32, mut f: impl FnMut()) -> Duration {
    let started = Instant::now();
    for _ in 0..n {
        f();
    }
    started.elapsed() / n
}

fn hit(i: usize) -> SearchHit {
    let mut msg = IrcMessage::new("PRIVMSG", &["#big", &format!("the deploy failed again, attempt {i}, see the deploy log")]);
    msg.source = Some(Source { nick: "ann".into(), user: Some("a".into()), host: Some("h".into()) });
    msg.tags.insert("time".into(), iso_time(NOW - i as i64 * 1000));
    SearchHit { network: CONN.into(), target: "#big".into(), msg }
}

fn channels(n: usize) -> Vec<ChannelInfo> {
    (0..n).map(|i| ChannelInfo { name: format!("#Chan-{}", (i * 7919) % n), users: (i % 900) as u32, topic: format!("\x02Topic\x02 number {i}") }).collect()
}

#[test]
#[ignore = "timing; run by hand"]
fn timings() {
    let mut app = big(MEMBERS, LINES);
    let id = id_of(&app, "#big");

    let t = per(20, || {
        std::hint::black_box(app.member_rows(&id, ""));
    });
    eprintln!("member_rows, 5k members:            {t:?}");
    let t = per(20, || {
        std::hint::black_box(buf(&app, "#big").sorted_members(app.conn(CONN).unwrap().prefix()).len());
    });
    eprintln!("sorted_members, 5k members:         {t:?}");
    let mut joined = 0;
    let t = per(20, || {
        joined += 1;
        feed(&mut app, &[&format!(":fresh{joined}!u@h JOIN #big")]);
        std::hint::black_box(buf(&app, "#big").sorted_members(app.conn(CONN).unwrap().prefix()).len());
    });
    eprintln!("  the same after someone joins:     {t:?}");

    let mut n = LINES;
    let started = Instant::now();
    for _ in 0..200 {
        n += 1;
        feed(&mut app, &[&format!("@msgid=m{n};time={} :User0!u@h PRIVMSG #big :another", iso_time(NOW + n as i64))]);
        assert!(buf(&app, "#big").find_msgid(&format!("m{}", n - 500)).is_some());
    }
    eprintln!("line in + find_msgid, 10k lines:    {:?}", started.elapsed() / 200);

    app.search_open();
    app.search_set_query("deploy log from:us");
    let hits: Vec<SearchHit> = (0..30).map(hit).collect();
    let t = per(50, || {
        for h in &hits {
            std::hint::black_box(app.search_hit_view(h));
        }
    });
    eprintln!("search_hit_view, 30 visible rows:   {t:?}");
    let t = per(20, || {
        std::hint::black_box(app.search_suggestions());
    });
    eprintln!("search_suggestions, from: in #big:  {t:?}");
    app.search_close();

    app.browse_channels(CONN);
    app.conn_mut(CONN).unwrap().channel_list = Some(ChannelList::new(false, channels(20_000), NOW));
    for sort in [ChannelSort::Users, ChannelSort::Name, ChannelSort::Topic] {
        app.browser_set_sort(sort);
        let first = per(1, || {
            std::hint::black_box(app.browser_view().map(|v| v.total));
        });
        let t = per(10, || {
            std::hint::black_box(app.browser_view().map(|v| v.total));
        });
        eprintln!("browser_view, 20k channels, {sort:?}: {first:?} after the sort changed, then {t:?}");
    }

    let t = per(20, || {
        // A different filter each time, so nothing is served from the cache.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let f = format!("line {}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 10);
        std::hint::black_box(app.timeline(&id, &f).map(|t| t.kept.len()));
    });
    eprintln!("timeline with a filter, 10k lines:  {t:?}");
}

// ── Revisions ─────────────────────────────────────────────────

#[test]
fn typing_moves_the_revision_but_not_what_the_rest_of_the_window_goes_by() {
    let mut app = big(20, 5);
    let id = id_of(&app, "#big");
    sent(&mut app);
    let (rev, chrome, members, lines) = (app.revision(), app.chrome_revision(), buf(&app, "#big").members_rev(), buf(&app, "#big").lines_rev());
    app.composer_edit(&id, "/jo", 3);
    app.composer_set_caret(&id, 1);
    app.composer_key(&id, crate::composer::ComposerKey::Tab, false);
    assert_eq!(app.composer(&id).unwrap().text, "/join ", "the draft did change");
    assert!(app.revision() > rev, "so the composer redraws");
    assert_eq!(app.chrome_revision(), chrome, "the sidebar, header and messages have nothing new to show");
    assert_eq!(buf(&app, "#big").members_rev(), members);

    feed(&mut app, &[":User0!u@h PRIVMSG #big :hi"]);
    assert!(app.chrome_revision() > chrome, "a line is for everyone");
    assert!(buf(&app, "#big").lines_rev() > lines);
    assert_eq!(buf(&app, "#big").members_rev(), members, "but nobody came or went");
    feed(&mut app, &[":newcomer!u@h JOIN #big"]);
    assert!(buf(&app, "#big").members_rev() > members);
}

#[test]
fn the_reconnect_countdown_counts_as_a_change_each_second() {
    let mut app = big(2, 1);
    app.handle_events(&[IrcEvent::Status { conn: CONN.into(), status: ConnStatus::Disconnected, error: None, retry_in: Some(5) }]);
    let label = |app: &App| app.sidebar()[0].status_label.clone();
    assert_eq!(label(&app), "retrying in 5s");
    app.tick();
    assert!(app.next_wakeup().is_some_and(|t| t <= NOW + 501), "awake for the moment 5 becomes 4");
    advance(&mut app, 500);
    assert_eq!(label(&app), "retrying in 5s");
    let chrome = app.chrome_revision();
    advance(&mut app, 1);
    assert_eq!(label(&app), "retrying in 4s");
    assert!(app.chrome_revision() > chrome, "or a sidebar built once would keep saying 5s");
    assert_eq!(app.next_wakeup(), Some(NOW + 1501), "and again for 3");
    // Once the count is over nothing keeps changing.
    advance(&mut app, 10_000);
    let chrome = app.chrome_revision();
    advance(&mut app, 5000);
    assert_eq!((label(&app), app.chrome_revision()), ("retrying in 0s".to_string(), chrome));
}

// ── Members ───────────────────────────────────────────────────

fn order(app: &App) -> Vec<String> {
    buf(app, "#big").sorted_members(app.conn(CONN).unwrap().prefix()).iter().map(|m| format!("{}{}", m.prefix, m.nick)).collect()
}

/// The order worked out the slow way: by rank, then by folded nick.
fn expected(app: &App) -> Vec<String> {
    let c = app.conn(CONN).unwrap();
    let rank = |m: &crate::buffer::Member| m.top_prefix().and_then(|s| c.prefix().rank(s)).unwrap_or(usize::MAX);
    let mut v: Vec<&crate::buffer::Member> = buf(app, "#big").members().collect();
    v.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| collate(&c.fold(&a.nick), &c.fold(&b.nick))));
    v.iter().map(|m| format!("{}{}", m.prefix, m.nick)).collect()
}

#[test]
fn members_are_sorted_once_and_again_only_when_they_change() {
    let mut app = big(300, 3);
    let id = id_of(&app, "#big");
    assert_eq!(order(&app), expected(&app));
    assert_eq!(order(&app)[0], "@[110]guest", "ops first; punctuation before digits before letters");
    let sorts = buf(&app, "#big").member_sorts();

    // None of this changes who is here.
    app.composer_edit(&id, "hello", 5);
    feed(&mut app, &[":User0!u@h PRIVMSG #big :hi", "@+typing=active :User3!u@h TAGMSG #big"]);
    assert_eq!((app.member_rows(&id, "").len(), app.member_rows(&id, "user").len()), (303, 203), "300 people under 3 headings; the find text narrows them");
    assert_eq!(order(&app), expected(&app));
    assert_eq!(buf(&app, "#big").member_sorts(), sorts, "no sort for a keystroke, a message or a filter");

    for change in [":Zed!u@h JOIN #big", ":srv MODE #big +o Zed", ":Zed!u@h NICK aardvark", ":User3!u@h PART #big", ":aardvark!u@h QUIT :bye"] {
        feed(&mut app, &[change]);
        assert_eq!(order(&app), expected(&app), "after {change}");
    }
    assert_eq!(buf(&app, "#big").member_sorts(), sorts + 5);
    feed(&mut app, &[":srv 353 me = #big :@solo me", ":srv 366 me #big :End"]);
    assert_eq!(order(&app), ["@solo", "me"], "a new NAMES reply replaces everyone");
}

#[test]
fn members_follow_a_change_of_casemapping_and_prefixes() {
    let mut app = big(0, 0);
    feed(&mut app, &[":srv 353 me = #big :+[Zed] @amy {bob}", ":srv 366 me #big :End"]);
    assert_eq!(order(&app), ["@amy", "+[Zed]", "{bob}"]);
    let roster = app.conn(CONN).unwrap().roster_rev();
    let isupport = [("CHANTYPES", "#"), ("PREFIX", "(vo)+@"), ("CASEMAPPING", "rfc1459")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    app.handle_events(&[IrcEvent::Isupport { conn: CONN.into(), isupport }]);
    assert_eq!(order(&app), ["+[Zed]", "@amy", "{bob}"], "voice now outranks op");
    assert!(buf(&app, "#big").member("{ZED}").is_some(), "and {{}} fold to [] under rfc1459");
    assert!(app.conn(CONN).unwrap().roster_rev() > roster, "a member list built before is stale");
    let roster = app.conn(CONN).unwrap().roster_rev();
    feed(&mut app, &[":srv METADATA amy display-name * :Amy A."]);
    assert!(app.conn(CONN).unwrap().roster_rev() > roster, "so is one from before a display name changed");
}

// ── The msgid index ───────────────────────────────────────────

fn msg(id: u64, time: i64, msgid: &str) -> Line {
    let mut l = Line::new(id, time, LineType::Privmsg, "a", msgid);
    l.msgid = Some(msgid.to_string());
    l
}

#[test]
fn the_msgid_index_grows_with_live_lines_instead_of_being_rebuilt() {
    let mut app = big(3, 50);
    assert_eq!(buf(&app, "#big").find_msgid("m7").map(|l| l.text.as_str()), Some("line 7 about the deploy"));
    let builds = buf(&app, "#big").msgid_index_builds();
    for i in 50..150 {
        feed(&mut app, &[&format!("@msgid=m{i};time={} :User0!u@h PRIVMSG #big :line {i}", iso_time(NOW + i))]);
        assert_eq!(buf(&app, "#big").find_msgid(&format!("m{i}")).map(|l| l.text.clone()), Some(format!("line {i}")));
        assert!(buf(&app, "#big").find_msgid("m7").is_some());
    }
    assert_eq!(buf(&app, "#big").msgid_index_builds(), builds, "100 lines in, the index was never built again");
    assert!(buf(&app, "#big").find_msgid("nope").is_none());
}

#[test]
fn the_msgid_index_stays_right_when_lines_move() {
    let mut app = big(3, 0);
    let b = app.conn_mut(CONN).unwrap().buffer_mut("#big").unwrap();
    let find = |b: &crate::Buffer, m: &str| b.find_msgid(m).map(|l| (l.id, l.redacted));
    for i in 0..10 {
        b.push(msg(i + 1, 1000 + i as i64 * 10, &format!("a{i}")));
    }
    assert_eq!(find(b, "a4"), Some((5, false)));

    // A line with an older server time slots in before the end.
    b.push(msg(50, 1015, "late"));
    assert_eq!(b.lines()[2].msgid.as_deref(), Some("late"));
    for (m, id) in [("late", 50), ("a1", 2), ("a2", 3), ("a9", 10)] {
        assert_eq!(find(b, m), Some((id, false)), "{m} after an insert");
    }

    // History merged in ahead of everything.
    b.merge(vec![msg(60, 500, "old1"), msg(61, 600, "old2"), msg(62, 1000, "a0")]);
    assert_eq!(b.lines().len(), 13, "a0 was already here");
    for (m, id) in [("old1", 60), ("old2", 61), ("a0", 1), ("late", 50), ("a9", 10)] {
        assert_eq!(find(b, m), Some((id, false)), "{m} after a merge");
    }

    b.redact("a4");
    assert_eq!(find(b, "a4"), Some((5, true)), "a deleted message is still found, as deleted");
    b.react("a5", "+1", "bob");
    assert_eq!(b.find_msgid("a5").map(|l| l.reactions.len()), Some(1));

    b.set_lines(vec![msg(70, 10, "x"), msg(71, 20, "y")]);
    assert_eq!((find(b, "y"), find(b, "a4")), (Some((71, false)), None));
    b.push(msg(72, 30, "z"));
    assert_eq!(find(b, "z"), Some((72, false)));
    b.clear();
    assert_eq!((find(b, "x"), find(b, "z")), (None, None));
    b.push(msg(73, 40, "again"));
    assert_eq!(find(b, "again"), Some((73, false)));
}

#[test]
fn the_msgid_index_follows_the_trim_at_the_line_cap() {
    let mut app = big(3, 0);
    let b = app.conn_mut(CONN).unwrap().buffer_mut("#big").unwrap();
    b.set_lines((0..MAX_LINES as u64).map(|i| msg(i + 1, i as i64, &format!("m{i}"))).collect());
    assert!(b.find_msgid("m0").is_some());
    let builds = b.msgid_index_builds();
    for i in MAX_LINES as u64..MAX_LINES as u64 + 5 {
        b.push(msg(i + 1, i as i64, &format!("m{i}")));
    }
    assert_eq!(b.lines().len(), TRIM_TO + 4, "the first push past the cap trimmed");
    let cut = MAX_LINES + 1 - TRIM_TO;
    assert!(b.find_msgid(&format!("m{}", cut - 1)).is_none(), "trimmed lines are gone from the index");
    for i in [cut, cut + 1, MAX_LINES - 1, MAX_LINES, MAX_LINES + 4] {
        assert_eq!(b.find_msgid(&format!("m{i}")).map(|l| l.id), Some(i as u64 + 1), "m{i}");
    }
    assert_eq!(b.msgid_index_builds(), builds, "and trimming did not rebuild it");
}

// ── Search ────────────────────────────────────────────────────

#[test]
fn the_search_marker_is_compiled_once_per_query() {
    let mut app = big(3, 3);
    app.search_open();
    app.search_set_query("deploy log from:ann");
    let hits: Vec<SearchHit> = (0..30).map(hit).collect();
    for _ in 0..3 {
        for h in &hits {
            let v = app.search_hit_view(h);
            assert_eq!(v.parts.iter().filter(|(_, on)| *on).map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["deploy", "deploy", "log"]);
        }
    }
    assert_eq!(app.search_panel().marker_builds(), 1, "90 rows, one pattern");
    app.search_set_query("attempt");
    assert_eq!(
        app.search_hit_view(&hits[4]).parts,
        [("the deploy failed again, ".into(), false), ("attempt".into(), true), (" 4, see the deploy log".into(), false)]
    );
    assert_eq!(app.search_panel().marker_builds(), 2);
    app.search_set_query("from:ann");
    assert_eq!(app.search_hit_view(&hits[0]).parts.len(), 1, "a query of filters marks nothing");
}

#[test]
fn search_suggestions_list_each_name_once_recent_speakers_first() {
    let mut app = big(40, 0);
    feed(&mut app, &[":user_1!u@h PRIVMSG #big :one", ":User0!u@h PRIVMSG #big :two", ":USER_1!u@h PRIVMSG #big :three", ":user_4!u@h PRIVMSG me :psst"]);
    app.search_open();
    app.search_set_query("x from:user");
    let got = app.search_suggestions();
    assert_eq!(&got[..2], ["USER_1", "User0"], "the latest speakers lead, once each whatever their case");
    assert_eq!(got.len(), 8);
    let mut unique: Vec<String> = got.iter().map(|n| n.to_ascii_lowercase()).collect();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 8);
    app.search_set_query("x from:user_4");
    assert!(app.search_suggestions().is_empty(), "nothing to offer once the only match is typed out");
}

// ── Channel browser ───────────────────────────────────────────

#[test]
fn the_channel_browser_is_filtered_and_sorted_once_until_something_changes() {
    let mut app = big(0, 0);
    let list = [":srv 321 me Channel :Users Name", ":srv 322 me #b 3 :zebra talk", ":srv 322 me #A 12 :Apple pie", ":srv 322 me #c 12 :", ":srv 323 me :End"];
    feed(&mut app, &list);
    app.browse_channels(CONN);
    let names = |app: &App| app.browser_view().unwrap().items.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&app), ["#A", "#c", "#b"]);
    let built = app.browser_builds();
    // Frames, keystrokes elsewhere and unrelated traffic leave it alone.
    let id = id_of(&app, "#big");
    app.composer_edit(&id, "hi", 2);
    feed(&mut app, &[":x!u@h PRIVMSG #big :hello"]);
    for _ in 0..50 {
        assert_eq!(names(&app), ["#A", "#c", "#b"]);
    }
    assert_eq!(app.browser_builds(), built);
    assert!(std::sync::Arc::ptr_eq(&app.browser_view().unwrap(), &app.browser_view().unwrap()), "the same rows are handed out, not copies");

    app.browser_set_query(" PIE ");
    assert_eq!(names(&app), ["#A"]);
    app.browser_set_query("pie");
    assert_eq!((names(&app), app.browser_builds()), (vec!["#A".to_string()], built + 1), "the same filter, trimmed and folded, is no change");
    app.browser_set_query("");
    app.browser_set_sort(ChannelSort::Users);
    assert_eq!(names(&app), ["#b", "#A", "#c"], "the other direction");
    app.browser_set_sort(ChannelSort::Name);
    assert_eq!(names(&app), ["#A", "#b", "#c"]);
    assert_eq!(app.browser_builds(), built + 3, "one build per view asked for after a change");

    // A refreshed list of the same size, at the same instant, is still a new list.
    feed(&mut app, &[list[0], ":srv 322 me #x 1 :", ":srv 322 me #y 2 :", ":srv 322 me #z 3 :", list[4]]);
    assert_eq!(names(&app), ["#x", "#y", "#z"]);
    app.refresh_channel_list(CONN);
    assert!(app.browser_view().unwrap().loading);
    app.close_channel_browser();
    assert!(app.browser_view().is_none());
}

#[test]
fn the_sort_buttons_say_which_way_they_sort() {
    let mut app = big(0, 0);
    let label = |app: &App| (app.browser.sort_label(ChannelSort::Users), app.browser.sort_label(ChannelSort::Name));
    assert_eq!(label(&app), ("Most users", "Name"));
    app.browser_set_sort(ChannelSort::Users);
    assert_eq!(label(&app), ("Fewest users", "Name"));
    app.browser_set_sort(ChannelSort::Name);
    assert_eq!(label(&app), ("Most users", "Name"), "the other button offers its usual direction");
    app.browser_set_sort(ChannelSort::Name);
    assert_eq!(label(&app), ("Most users", "Name, Z to A"));
}

// ── Timeline ──────────────────────────────────────────────────

#[test]
fn a_filtered_timeline_lists_what_it_kept_and_shows_exactly_that() {
    use crate::timeline::Item;
    let mut app = big(5, 40);
    feed(&mut app, &[":late!u@h JOIN #big", ":late!u@h PRIVMSG #big :line 3 again"]);
    let id = id_of(&app, "#big");
    let all = app.timeline(&id, "").unwrap();
    assert_eq!(all.kept, (0..42).collect::<Vec<_>>());
    let t = app.timeline(&id, " LINE 3 ").unwrap();
    assert_eq!(t.kept, [3, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 41]);
    let shown: Vec<usize> = t.items.iter().filter_map(|i| if let Item::Line { line, .. } = i { Some(*line) } else { None }).collect();
    assert_eq!(shown, t.kept);
    app.update_settings(|s| s.membership = crate::types::Membership::Hide);
    assert_eq!(app.timeline(&id, "").unwrap().kept.len(), 41, "the hidden join is not kept either");
}

#[test]
fn a_closed_buffer_takes_its_cached_timeline_with_it() {
    let mut app = big(2, 5);
    feed(&mut app, &[":me!u@h JOIN #other", ":x!u@h PRIVMSG #other :hi", ":pal!u@h PRIVMSG me :psst"]);
    let ids = [id_of(&app, "#big"), id_of(&app, "#other"), id_of(&app, "pal")];
    let cached = |app: &App| app.timeline_cache.borrow().len();
    for id in &ids {
        assert!(app.timeline(id, "").is_some());
    }
    assert_eq!(cached(&app), 3);
    app.close_buffer(&ids[2]);
    assert_eq!(cached(&app), 2, "closing a conversation");
    app.close_buffer(&ids[1]);
    assert_eq!(cached(&app), 1, "leaving a channel");
    assert!(app.timeline(&ids[1], "").is_none());
    app.handle_events(&[IrcEvent::ConnRemoved { conn: CONN.into() }]);
    assert_eq!(cached(&app), 0, "removing the network");
}
