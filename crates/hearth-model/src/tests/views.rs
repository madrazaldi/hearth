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
