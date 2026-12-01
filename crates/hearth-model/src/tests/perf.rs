//! The hot paths on a busy channel (5k members, 10k lines): what they
//! return, and that the caches hold.

use crate::buffer::collate;
use crate::irc::iso_time;
use crate::testing::*;
use crate::types::{ConnStatus, IrcEvent, ServerConfig};
use crate::App;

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
