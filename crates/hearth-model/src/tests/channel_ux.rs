//! Channel state and buffer handling: live modes, list modes, member
//! hydration, extra commands, read state, pins, drafts and navigation.

use crate::testing::*;
use crate::App;

fn setup(caps: &[&str], isupport: &[(&str, &str)]) -> App {
    let mut app = new_app();
    connect(&mut app, caps, isupport);
    app
}

fn join_with(app: &mut App, chan: &str, names: &str) {
    feed(app, &[&format!(":me!u@h JOIN {chan}"), &format!(":srv 353 me = {chan} :{names}"), &format!(":srv 366 me {chan} :End of /NAMES list.")]);
}

// ── Live channel modes ────────────────────────────────────────

#[test]
fn mode_changes_keep_the_channel_modes_in_sync() {
    let mut app = setup(&[], &[("CHANMODES", "beI,k,l,imnpst")]);
    join_with(&mut app, "#a", "@me ann");
    feed(&mut app, &[":srv 324 me #a +nt"]);
    assert_eq!(buf(&app, "#a").modes, "+nt");
    feed(&mut app, &[":ann!u@h MODE #a +ml-t 25"]);
    assert_eq!(buf(&app, "#a").modes, "+nml 25");
    assert_eq!(buf(&app, "#a").mode('l'), Some(Some("25")));
    // A prefix and a ban take arguments without becoming channel settings.
    feed(&mut app, &[":ann!u@h MODE #a +ob-l me bad!*@*"]);
    assert_eq!(buf(&app, "#a").modes, "+nm");
    assert_eq!(buf(&app, "#a").member("me").unwrap().prefix, "@");
    feed(&mut app, &[":ann!u@h MODE #a +k secret", ":ann!u@h MODE #a -k *"]);
    assert_eq!(buf(&app, "#a").modes, "+nm");
}

#[test]
fn a_hidden_key_keeps_the_one_we_know() {
    let mut app = setup(&[], &[]);
    join_with(&mut app, "#a", "@me");
    feed(&mut app, &[":srv 324 me #a +ntk hunter2", ":ann!u@h MODE #a +k *"]);
    assert_eq!(buf(&app, "#a").modes, "+ntk hunter2");
}

// ── List modes ────────────────────────────────────────────────

#[test]
fn ban_and_exception_lists_are_collected_shown_and_kept_up() {
    let mut app = setup(&[], &[("CHANMODES", "beIq,k,l,imnpst")]);
    join_with(&mut app, "#a", "@me ann");
    feed(
        &mut app,
        &[
            ":srv 367 me #a *!*@bad.host ann!u@h 1791817200",
            ":srv 367 me #a troll!*@*",
            ":srv 368 me #a :End of Channel Ban List",
            ":srv 349 me #a :End of Channel Exception List",
            ":srv 728 me #a q loud!*@* ann 1791817200",
            ":srv 729 me #a q :End of Channel Quiet List",
        ],
    );
    let b = buf(&app, "#a");
    let masks = |m: char| b.lists[&m].iter().map(|e| e.mask.clone()).collect::<Vec<_>>();
    assert_eq!(masks('b'), ["*!*@bad.host", "troll!*@*"]);
    assert_eq!((b.lists[&'b'][0].set_by.as_str(), b.lists[&'b'][0].set_at), ("ann", 1_791_817_200_000));
    assert!(b.lists[&'e'].is_empty());
    assert_eq!(masks('q'), ["loud!*@*"]);
    let shown: Vec<_> = b.lines().iter().filter_map(|l| l.data.as_ref().and_then(|d| d.get("title")).cloned().or(Some(l.text.clone()))).collect();
    assert!(shown.contains(&"Bans on #a (2)".to_string()), "{shown:?}");
    assert!(shown.contains(&"No ban exceptions on #a".to_string()), "{shown:?}");
    assert!(b.lines().iter().any(|l| l.data.as_ref().and_then(|d| d.get("motd")).is_some_and(|t| t.contains("*!*@bad.host  set by ann on 2026-10-12"))));

    feed(&mut app, &[":ann!u@h MODE #a +b-b new!*@* troll!*@*"]);
    let b = buf(&app, "#a");
    assert_eq!(b.lists[&'b'].iter().map(|e| e.mask.as_str()).collect::<Vec<_>>(), ["*!*@bad.host", "new!*@*"]);
    assert_eq!(b.lists[&'b'][1].set_by, "ann");
}

#[test]
fn banlist_asks_the_server_for_the_list() {
    let mut app = setup(&[], &[]);
    join_with(&mut app, "#a", "@me");
    sent(&mut app);
    let id = id_of(&app, "#a");
    assert!(app.run_input(&id, "/banlist", None));
    assert_eq!(sent(&mut app), ["MODE #a +b"]);
    assert!(app.run_input(&id, "/banlist #b", None));
    assert_eq!(sent(&mut app), ["MODE #b +b"]);
}
