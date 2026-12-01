//! The logic behind the message and nick menus, the mentions panel, the
//! channel info drawer and the pickers.

use crate::testing::*;
use crate::App;

fn chat(caps: &[&str]) -> App {
    let mut app = new_app();
    connect(&mut app, caps, &[]);
    feed(
        &mut app,
        &[
            ":me!u@h JOIN #a",
            ":srv 353 me = #a :@me ann bob",
            ":srv 366 me #a :End of /NAMES list.",
            "@msgid=m1 :ann!u@ann.example PRIVMSG #a :see https://example.com/x for \x02more\x02",
            ":bob!u@h PRIVMSG #a :\x01ACTION waves\x01",
            "@msgid=m3 :me!u@h PRIVMSG #a :mine",
            ":bob!u@h JOIN #a",
        ],
    );
    app.open(&id_of(&app, "#a"));
    sent(&mut app);
    app
}

fn line_id(app: &App, text: &str) -> u64 {
    buf(app, "#a").lines().iter().find(|l| l.text.contains(text)).unwrap_or_else(|| panic!("no line with {text:?}")).id
}

#[test]
fn the_message_menu_offers_what_the_line_and_server_allow() {
    let mut app = chat(&["message-tags", "draft/react", "draft/reply"]);
    let id = id_of(&app, "#a");
    let m = app.message_menu(&id, line_id(&app, "example.com")).unwrap();
    assert_eq!(m.sender.as_deref(), Some("ann"));
    assert!(m.can_reply && m.can_react && m.can_copy);
    assert_eq!(m.link.as_deref(), Some("https://example.com/x"));
    assert!(!m.sender_ignored);

    // Without a msgid there is nothing to reply or react to.
    let m = app.message_menu(&id, line_id(&app, "waves")).unwrap();
    assert!(!m.can_reply && !m.can_react && m.link.is_none());
    // Our own line has no sender to query, whois or ignore.
    assert_eq!(app.message_menu(&id, line_id(&app, "mine")).unwrap().sender, None);
    // Events have no menu.
    let join = buf(&app, "#a").lines().iter().rev().find(|l| l.kind == crate::types::LineType::Join).unwrap().id;
    assert!(app.message_menu(&id, join).is_none());

    app.ignore("ann");
    assert!(app.message_menu(&id, line_id(&app, "example.com")).unwrap().sender_ignored);
}

#[test]
fn quoting_puts_the_message_ahead_of_the_draft() {
    let mut app = chat(&[]);
    let id = id_of(&app, "#a");
    app.composer_edit(&id, "agreed", 6);
    let line = buf(&app, "#a").line_by_id(line_id(&app, "example.com")).unwrap().clone();
    app.composer_quote(&id, &line);
    let c = app.composer(&id).unwrap();
    assert_eq!(c.text, "> <ann> see https://example.com/x for more agreed");
    assert_eq!(c.caret, c.text.len());

    let action = buf(&app, "#a").line_by_id(line_id(&app, "waves")).unwrap().clone();
    app.composer_edit(&id, "", 0);
    app.composer_quote(&id, &action);
    assert_eq!(app.composer(&id).unwrap().text, "> * bob waves ");
}

#[test]
fn the_nick_menu_bans_by_host_when_it_is_known() {
    let mut app = chat(&[]);
    let id = id_of(&app, "#a");
    feed(&mut app, &[":srv 352 me #a u ann.example srv ann H :0 Ann"]);
    let m = app.nick_menu(&id, "ann").unwrap();
    assert!(m.can_moderate, "we are an operator here");
    assert_eq!(m.ban_mask, "*!*@ann.example");
    assert_eq!(app.nick_menu(&id, "nobody").unwrap().ban_mask, "nobody!*@*");
}

#[test]
fn mentions_from_every_buffer_are_listed_newest_first_and_open_at_the_message() {
    let mut app = chat(&[]);
    feed(&mut app, &[":me!u@h JOIN #b", ":srv 366 me #b :End of /NAMES list."]);
    feed(&mut app, &["@time=2026-10-12T14:00:00.000Z;msgid=x1 :ann!u@h PRIVMSG #b :me: old news"]);
    feed(&mut app, &["@time=2026-10-12T14:30:00.000Z :zed!u@h PRIVMSG me :hey me, you there?"]);
    feed(&mut app, &["@time=2026-10-12T14:40:00.000Z :bob!u@h PRIVMSG #a :nothing for you"]);
    feed(&mut app, &["@time=2026-10-12T14:50:00.000Z;msgid=x3 :bob!u@h PRIVMSG #a :ping me"]);
    let rows = app.mentions();
    let seen: Vec<(&str, &str)> = rows.iter().map(|r| (r.nick.as_str(), r.place.as_str())).collect();
    assert_eq!(seen, [("bob", "#a · c"), ("zed", "zed"), ("ann", "#b · c")]);
    assert_eq!(rows[0].text, "ping me");
    assert!(rows[0].when.contains(':'), "today's show the clock: {}", rows[0].when);

    app.toggle_mentions();
    assert!(app.mentions_open);
    let b = rows[2].clone();
    app.open_mention(&b);
    assert!(!app.mentions_open, "the panel closes");
    assert_eq!(app.active(), Some(&b.buf));
    let focus = buf(&app, "#b").focus.clone().expect("the buffer is asked to show the message");
    assert_eq!((focus.time, focus.msgid.as_deref()), (b.time, Some("x1")));
}

#[test]
fn channel_details_show_the_topic_modes_bans_and_a_link() {
    let mut app = chat(&[]);
    app.servers.push(hearth_core::config::ServerConfig {
        id: CONN.into(),
        name: "Test".into(),
        host: "irc.example.org".into(),
        port: 6697,
        tls: true,
        ..Default::default()
    });
    let id = id_of(&app, "#a");
    feed(
        &mut app,
        &[
            ":srv 332 me #a :Welcome home",
            ":srv 333 me #a ann!u@h 1791810000",
            ":srv 324 me #a +ntkl hunter2 25",
            ":srv 367 me #a bad!*@* ann!u@h 1791810000",
            ":srv 368 me #a :End of channel ban list",
        ],
    );
    let d = app.channel_details(&id).unwrap();
    assert_eq!(d.topic, "Welcome home");
    assert!(d.topic_note.as_deref().unwrap().starts_with("Set by ann \u{b7} "), "{:?}", d.topic_note);
    assert_eq!(d.modes, "+ntkl", "the key stays hidden");
    assert_eq!(d.mode_notes, ["At most 25 members", "Needs a key to join"]);
    assert_eq!(d.members, 3);
    assert_eq!(d.bans.len(), 1);
    assert_eq!(d.bans[0].mask, "bad!*@*");
    assert!(d.bans[0].note.starts_with("by ann"));
    assert!(d.can_moderate);
    assert_eq!(d.url.as_deref(), Some("ircs://irc.example.org/%23a"));
    assert_eq!(crate::channel_info::channel_url("h", 6667, false, "#c++"), "irc://h/%23c%2B%2B");
    assert_eq!(crate::channel_info::channel_url("h", 7000, true, "#x"), "ircs://h:7000/%23x");
    assert!(app.channel_details(&crate::BufId::server(CONN)).is_none());
}

#[test]
fn the_member_toggle_brings_the_list_back_over_the_info_drawer() {
    let mut app = chat(&[]);
    assert!(app.settings.show_members);
    app.toggle_channel_info();
    assert!(app.channel_info_open);
    app.toggle_members();
    assert!(!app.channel_info_open && app.settings.show_members, "the list shows again rather than hiding");
    app.toggle_members();
    assert!(!app.settings.show_members);
}

#[test]
fn the_pickers_insert_at_the_caret_and_colour_the_selection() {
    let mut app = chat(&[]);
    let id = id_of(&app, "#a");
    app.composer_edit(&id, "hi there", 2);
    app.composer_insert_at(&id, 2, 2, "👋");
    let c = app.composer(&id).unwrap();
    assert_eq!((c.text.as_str(), c.caret), ("hi👋 there", 6));
    // A selection is replaced.
    app.composer_insert_at(&id, 7, 12, "🌍");
    assert_eq!(app.composer(&id).unwrap().text, "hi👋 🌍");

    app.composer_edit(&id, "red alert", 0);
    app.composer_color(&id, 0, 3, 4);
    let c = app.composer(&id).unwrap();
    assert_eq!(c.text, "\x0304red\x03 alert");
    assert_eq!(c.caret, "\x0304red\x03".len());
    let spans = crate::format::parse_formatting(&c.text);
    assert_eq!(spans[0].text, "red");
    assert!(spans[0].fg.is_some(), "the code parses as a colour");
    // Without a selection the colour starts at the caret, two digits so "1" typed next stays text.
    app.composer_edit(&id, "x", 1);
    app.composer_color(&id, 1, 1, 2);
    assert_eq!(app.composer(&id).unwrap().text, "x\x0302");
    assert_eq!(crate::format::IRC_COLOR_NAMES.len(), 16);
    assert!(!crate::emoji::search_emoji("", 64).is_empty(), "an empty search shows emoji to pick from");
}
