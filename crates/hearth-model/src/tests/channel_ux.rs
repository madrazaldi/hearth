//! Channel state and buffer handling: live modes, list modes, member
//! hydration, extra commands, read state, pins, drafts and navigation.

use crate::testing::*;
use crate::App;

fn setup(caps: &[&str], isupport: &[(&str, &str)]) -> App {
    let mut app = new_app();
    // The sidebar lists configured servers only.
    app.servers.push(hearth_core::config::ServerConfig { id: CONN.into(), name: "Test".into(), ..Default::default() });
    connect(&mut app, caps, isupport);
    app
}

/// The app after a restart with these saved settings.
fn restarted(settings: &crate::types::Settings) -> App {
    let mut app = new_app();
    app.settings = settings.clone();
    app.servers.push(hearth_core::config::ServerConfig { id: CONN.into(), name: "Test".into(), ..Default::default() });
    connect(&mut app, &[], &[]);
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
fn opening_asks_for_the_modes_and_a_rejoin_forgets_the_old_ones() {
    let mut app = setup(&[], &[]);
    join_with(&mut app, "#a", "@me");
    assert!(sent(&mut app).iter().all(|l| !l.starts_with("MODE #a")), "a channel nobody looks at can wait");
    app.open(&id_of(&app, "#a"));
    assert!(sent(&mut app).contains(&"MODE #a".to_string()));
    feed(&mut app, &[":srv 324 me #a +im"]);
    feed(&mut app, &[":me!u@h PART #a", ":me!u@h JOIN #a"]);
    assert_eq!(buf(&app, "#a").modes, "", "nothing until the new 324");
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

// ── Commands ──────────────────────────────────────────────────

fn chan_app(caps: &[&str]) -> (App, crate::BufId) {
    let mut app = setup(caps, &[]);
    join_with(&mut app, "#a", "@me ann");
    sent(&mut app);
    let id = id_of(&app, "#a");
    (app, id)
}

#[test]
fn kickban_bans_by_host_when_known_then_kicks() {
    let (mut app, id) = chan_app(&[]);
    feed(&mut app, &[":srv 352 me #a ann ann.example srv ann H :0 Ann"]);
    sent(&mut app);
    assert!(app.run_input(&id, "/kickban ann spam", None));
    assert_eq!(sent(&mut app), ["MODE #a +b *!*@ann.example", "KICK #a ann :spam"]);
    assert!(app.run_input(&id, "/kickban zed", None));
    assert_eq!(sent(&mut app), ["MODE #a +b zed!*@*", "KICK #a zed"]);
    assert!(app.run_input(&id, "/kickban *!*@evil.example", None));
    assert_eq!(sent(&mut app), ["MODE #a +b *!*@evil.example"], "a mask is banned, not kicked");
}

#[test]
fn a_buffer_marked_unread_from_elsewhere_is_read_once_opened() {
    let mut app = setup(&[], &[]);
    for c in ["#a", "#b"] {
        join_with(&mut app, c, "@me ann");
    }
    app.set_now(1_000_000);
    chat(&mut app, "#b", 2);
    let (a, b) = (id_of(&app, "#a"), id_of(&app, "#b"));
    app.open(&b);
    app.mark_seen(&b);
    app.open(&a);
    app.mark_unread(&b);
    assert_eq!(app.summary(&b).unread, 1);
    app.open(&b);
    app.mark_seen(&b);
    assert_eq!(app.summary(&b).unread, 0);
}

#[test]
fn cycle_parts_and_rejoins_with_the_key() {
    let (mut app, id) = chan_app(&[]);
    feed(&mut app, &[":srv 324 me #a +k pw"]);
    assert!(app.run_input(&id, "/cycle brb", None));
    assert_eq!(sent(&mut app), ["PART #a :brb", "JOIN #a pw"]);
}

#[test]
fn who_whowas_and_cap_gated_setname_and_metadata() {
    let (mut app, id) = chan_app(&["labeled-response"]);
    assert!(app.run_input(&id, "/who *.example", None));
    assert!(app.run_input(&id, "/whowas ann", None));
    let out = sent(&mut app);
    assert!(out[0].ends_with("WHO *.example") && out[1].ends_with("WHOWAS ann"), "{out:?}");
    assert!(!app.run_input(&id, "/setname New Name", None), "needs the setname cap");
    assert!(!app.run_input(&id, "/metadata set avatar x", None), "needs draft/metadata-2");
    assert!(sent(&mut app).is_empty());

    let (mut app, id) = chan_app(&["setname", "draft/metadata-2"]);
    assert!(app.run_input(&id, "/setname New Name", None));
    assert!(app.run_input(&id, "/metadata set display-name Me Myself", None));
    assert!(app.run_input(&id, "/metadata get ann avatar", None));
    assert_eq!(sent(&mut app), ["SETNAME :New Name", "METADATA * SET display-name :Me Myself", "METADATA ann GET avatar"]);
    feed(&mut app, &[":ann!ann@h SETNAME :Ann Other"]);
    assert_eq!(buf(&app, "#a").member("ann").unwrap().realname.as_deref(), Some("Ann Other"));
}

#[test]
fn the_new_commands_are_listed_for_help_and_completion() {
    let names: Vec<String> = crate::commands::command_infos(&Default::default()).into_iter().map(|c| c.name).collect();
    for c in ["kickban", "banlist", "cycle", "who", "whowas", "setname", "metadata"] {
        assert!(names.iter().any(|n| n == c), "{c} missing");
    }
}

// ── Member hydration ──────────────────────────────────────────

#[test]
fn opening_asks_whox_once_and_fills_in_members_quietly() {
    let mut app = setup(&[], &[("WHOX", "")]);
    join_with(&mut app, "#a", "@me ann bob");
    join_with(&mut app, "#b", "@me ann bob");
    assert!(sent(&mut app).iter().all(|l| !l.starts_with("WHO ")), "nobody looks at them yet");
    app.open(&id_of(&app, "#a"));
    assert_eq!(sent(&mut app).iter().filter(|l| l.starts_with("WHO ")).collect::<Vec<_>>(), ["WHO #a %tcuhnfar,152"]);
    let before = buf(&app, "#a").lines().len();
    feed(
        &mut app,
        &[":srv 354 me 152 #a ann ann.host ann G annacct :Ann A", ":srv 354 me 152 #a bob bob.host bob H 0 :Bob B", ":srv 315 me #a :End of WHO list"],
    );
    let b = buf(&app, "#a");
    let ann = b.member("ann").unwrap();
    assert_eq!(
        (ann.user.as_deref(), ann.host.as_deref(), ann.account.as_deref(), ann.realname.as_deref(), ann.away),
        (Some("ann"), Some("ann.host"), Some("annacct"), Some("Ann A"), true)
    );
    assert_eq!(b.member("bob").unwrap().account, None);
    assert_eq!(b.lines().len(), before, "the automatic WHO prints nothing");

    // A later NAMES (from /names) keeps what WHO found, and asks no WHO.
    feed(&mut app, &[":srv 353 me = #a :@me ann bob", ":srv 366 me #a :End"]);
    let ann = buf(&app, "#a").member("ann").unwrap().clone();
    assert_eq!((ann.realname.as_deref(), ann.account.as_deref(), ann.host.as_deref()), (Some("Ann A"), Some("annacct"), Some("ann.host")));
    app.open(&crate::BufId::server(CONN));
    app.open(&id_of(&app, "#a"));
    assert!(sent(&mut app).iter().all(|l| !l.starts_with("WHO")));
    // Joining the channel on screen again asks as soon as the names are in.
    feed(&mut app, &[":me!u@h PART #a", ":me!u@h JOIN #a", ":srv 353 me = #a :@me ann bob"]);
    assert!(sent(&mut app).iter().all(|l| !l.starts_with("WHO")));
    feed(&mut app, &[":srv 366 me #a :End"]);
    assert_eq!(sent(&mut app).iter().filter(|l| l.starts_with("WHO ")).count(), 1);
}

#[test]
fn without_whox_a_plain_who_and_none_for_a_huge_channel() {
    let mut app = setup(&[], &[]);
    join_with(&mut app, "#a", "@me ann");
    app.open(&id_of(&app, "#a"));
    assert!(sent(&mut app).contains(&"WHO #a".to_string()));
    feed(&mut app, &[":srv 352 me #a ann ann.host srv ann H@ :0 Ann A", ":srv 315 me #a :End"]);
    assert_eq!(buf(&app, "#a").member("ann").unwrap().realname.as_deref(), Some("Ann A"));
    assert!(buf(&app, "#a").lines().iter().all(|l| !l.text.contains("End")));

    let names: Vec<String> = (0..600).map(|i| format!("u{i}")).collect();
    join_with(&mut app, "#big", &names.join(" "));
    app.open(&id_of(&app, "#big"));
    assert!(sent(&mut app).iter().all(|l| !l.starts_with("WHO")));
    // A WHO the user asks for is shown.
    feed(&mut app, &[":srv 352 me #big u1 h srv u1 H :0 U", ":srv 315 me #big :End of WHO list"]);
    assert!(buf(&app, "#a").lines().iter().chain(app.conn(CONN).unwrap().server.lines()).any(|l| l.text.contains("End of WHO list")));
}

// ── Navigation ────────────────────────────────────────────────

fn three_channels() -> App {
    let mut app = setup(&[], &[]);
    for c in ["#a", "#b", "#c"] {
        join_with(&mut app, c, "@me");
    }
    app.set_now(1_000_000);
    for c in ["#a", "#b", "#c"] {
        let id = id_of(&app, c);
        app.open(&id);
    }
    app
}

fn active_name(app: &App) -> String {
    app.active().unwrap().key.clone()
}

#[test]
fn ctrl_tab_walks_buffers_by_recent_use() {
    let mut app = three_channels();
    assert_eq!(active_name(&app), "#c");
    app.cycle_recent(1);
    assert_eq!(active_name(&app), "#b");
    // Held Ctrl, tapped again: further back in the same order.
    app.cycle_recent(1);
    assert_eq!(active_name(&app), "#a");
    app.cycle_recent(-1);
    assert_eq!(active_name(&app), "#b");
    // A fresh press later starts over from the new order: #b was used last, then #c.
    advance(&mut app, 5_000);
    app.cycle_recent(1);
    assert_eq!(active_name(&app), "#c");
    advance(&mut app, 5_000);
    app.cycle_recent(1);
    assert_eq!(active_name(&app), "#b");
}

#[test]
fn back_and_forward_retrace_opened_buffers() {
    let mut app = three_channels();
    assert!(!app.can_go_forward());
    app.go_back();
    assert_eq!(active_name(&app), "#b");
    app.go_back();
    assert_eq!(active_name(&app), "#a");
    app.go_forward();
    assert_eq!(active_name(&app), "#b");
    // Opening something new drops the forward history.
    let a = id_of(&app, "#a");
    app.open(&a);
    assert!(!app.can_go_forward());
    // Closed buffers are skipped.
    let b = id_of(&app, "#b");
    app.close_buffer(&b);
    let a = id_of(&app, "#a");
    app.open(&a);
    app.go_back();
    assert_ne!(active_name(&app), "#b");
}

#[test]
fn the_sidebar_toggle_is_a_saved_setting() {
    let mut app = setup(&[], &[]);
    assert!(app.settings.show_sidebar);
    app.toggle_sidebar();
    assert!(!app.settings.show_sidebar);
    advance(&mut app, 400);
    assert!(effects(&mut app).iter().any(|e| matches!(e, crate::Effect::SaveSettings { .. })));
}

// ── Read state, pins, folds, drafts ───────────────────────────

fn chat(app: &mut App, chan: &str, n: usize) {
    for i in 0..n {
        advance(app, 1000);
        feed(app, &[&format!(":ann!u@h PRIVMSG {chan} :hello {i}")]);
    }
}

#[test]
fn mark_unread_holds_while_open_and_network_and_all_mark_read() {
    let mut app = setup(&[], &[]);
    for c in ["#a", "#b"] {
        join_with(&mut app, c, "@me ann");
    }
    app.set_now(1_000_000);
    chat(&mut app, "#a", 2);
    chat(&mut app, "#b", 3);
    let (a, b) = (id_of(&app, "#a"), id_of(&app, "#b"));
    app.open(&a);
    app.mark_seen(&a);
    assert_eq!(app.summary(&a).unread, 0);

    app.mark_unread(&a);
    assert_eq!(app.summary(&a).unread, 1, "the newest message is unread again");
    app.mark_seen(&a);
    assert_eq!(app.summary(&a).unread, 1, "still open, still unread");
    app.open(&b);
    app.open(&a);
    app.mark_seen(&a);
    assert_eq!(app.summary(&a).unread, 0, "leaving and coming back reads it");

    app.mark_unread(&a);
    assert!(app.run_input(&a, "/markread network", None));
    assert_eq!((app.summary(&a).unread, app.summary(&b).unread), (0, 0));
    chat(&mut app, "#b", 1);
    app.mark_all_read();
    assert_eq!(app.summary(&b).unread, 0);
}

#[test]
fn pinned_buffers_sort_first_and_survive_a_restart() {
    let mut app = setup(&[], &[]);
    for c in ["#a", "#b", "#c"] {
        join_with(&mut app, c, "@me");
    }
    let names = |app: &App| app.sidebar().into_iter().filter(|n| n.buf.is_some()).map(|n| (n.name, n.pinned)).collect::<Vec<_>>();
    let c = id_of(&app, "#c");
    assert!(app.run_input(&c, "/pin", None));
    assert_eq!(names(&app), [("c".into(), true), ("a".into(), false), ("b".into(), false)]);
    // Stepping with Alt+Down follows the same order.
    let order: Vec<String> = app.all_buffer_ids().into_iter().map(|i| i.key).collect();
    assert_eq!(order, ["", "#c", "#a", "#b"]);

    let mut again = restarted(&app.settings);
    for c in ["#a", "#b", "#c"] {
        join_with(&mut again, c, "@me");
    }
    assert_eq!(names(&again)[0], ("c".into(), true));
    let c = id_of(&again, "#c");
    again.set_pinned(&c, false);
    assert_eq!(names(&again)[0], ("a".into(), false));
}

#[test]
fn a_folded_network_stays_folded_after_a_restart() {
    let mut app = setup(&[], &[]);
    app.toggle_collapsed(CONN);
    assert!(app.conn(CONN).unwrap().collapsed);
    let mut again = restarted(&app.settings);
    assert!(again.conn(CONN).unwrap().collapsed);
    again.toggle_collapsed(CONN);
    assert!(again.settings.collapsed.is_empty());
}

#[test]
fn drafts_stay_per_buffer_flag_the_sidebar_and_come_back_after_a_restart() {
    let mut app = setup(&[], &[]);
    for c in ["#a", "#b"] {
        join_with(&mut app, c, "@me");
    }
    let (a, b) = (id_of(&app, "#a"), id_of(&app, "#b"));
    app.open(&a);
    app.composer_set_text(&a, "half a thought");
    app.open(&b);
    assert_eq!(app.composer(&a).unwrap().text, "half a thought");
    let flag = |app: &App, name: &str| app.sidebar().into_iter().find(|n| n.name == name).unwrap().draft;
    assert!(flag(&app, "a") && !flag(&app, "b"));
    advance(&mut app, 1500);
    assert_eq!(app.settings.drafts.values().collect::<Vec<_>>(), ["half a thought"]);

    let mut again = restarted(&app.settings);
    for c in ["#a", "#b"] {
        join_with(&mut again, c, "@me");
    }
    assert!(flag(&again, "a"), "flagged before it is opened");
    let a = id_of(&again, "#a");
    again.open(&a);
    assert_eq!(again.composer(&a).unwrap().text, "half a thought");
    advance(&mut again, 1500);
    // Sending clears it, and the saved copy goes too.
    assert!(again.composer_submit(&a));
    advance(&mut again, 1500);
    assert!(again.settings.drafts.is_empty());
}

#[test]
fn quitting_saves_a_draft_its_timer_had_not_saved_yet() {
    let (mut app, id) = chan_app(&[]);
    effects(&mut app);
    app.composer_set_text(&id, "just typed");
    app.flush_saves();
    let saved = effects(&mut app).into_iter().find_map(|e| match e {
        crate::Effect::SaveSettings { settings } => Some(settings),
        _ => None,
    });
    assert_eq!(saved.expect("saved now").drafts.values().collect::<Vec<_>>(), ["just typed"]);
}

#[test]
fn a_draft_holding_a_password_is_never_saved() {
    let (mut app, id) = chan_app(&[]);
    app.composer_set_text(&id, "hello");
    advance(&mut app, 1500);
    assert_eq!(app.settings.drafts.values().collect::<Vec<_>>(), ["hello"]);
    app.composer_set_text(&id, "/msg NickServ identify hunter2");
    advance(&mut app, 1500);
    assert!(app.settings.drafts.is_empty(), "{:?}", app.settings.drafts);
}

// ── Composer ──────────────────────────────────────────────────

#[test]
fn formatting_keys_wrap_the_selection_or_open_a_pair_at_the_caret() {
    let (mut app, id) = chan_app(&[]);
    app.composer_set_text(&id, "say hello now");
    app.composer_wrap(&id, 4, 9, '\x02');
    let c = app.composer(&id).unwrap();
    assert_eq!((c.text.as_str(), c.caret), ("say \x02hello\x02 now", 11));
    app.composer_set_text(&id, "ab");
    app.composer_wrap(&id, 1, 1, '\x1d');
    let c = app.composer(&id).unwrap();
    assert_eq!((c.text.as_str(), c.caret), ("a\x1d\x1db", 2));
    // A selection that is not on character boundaries is left alone.
    app.composer_set_text(&id, "é");
    app.composer_wrap(&id, 0, 1, '\x1f');
    assert_eq!(app.composer(&id).unwrap().text, "é");
}

#[test]
fn the_composer_warns_when_a_line_will_be_split_and_sends_it_as_before() {
    let (mut app, id) = chan_app(&[]);
    app.composer_set_text(&id, "short");
    assert_eq!(app.composer_split_count(&id), None);
    let long = "word ".repeat(120);
    app.composer_set_text(&id, &long);
    let n = app.composer_split_count(&id).expect("a warning");
    assert!(n >= 2);
    app.composer_set_text(&id, &format!("/me {long}"));
    assert!(app.composer_split_count(&id).is_some());
    app.composer_set_text(&id, &format!("/topic {long}"));
    assert_eq!(app.composer_split_count(&id), None, "commands are not split");
    // Splitting itself is unchanged: the count matches what goes out.
    app.composer_set_text(&id, &long);
    assert!(app.composer_submit(&id));
    assert_eq!(sent(&mut app).iter().filter(|l| l.starts_with("PRIVMSG #a")).count(), n);

    // Multiline batches carry long lines whole.
    let mut app = new_app();
    connect_with(&mut app, ConnectOpts { caps: &["batch", "draft/multiline"], cap_values: &[("draft/multiline", "max-bytes=4096")], ..ConnectOpts::default() });
    join_with(&mut app, "#a", "@me");
    let id = id_of(&app, "#a");
    app.composer_set_text(&id, &format!("{long}\nsecond"));
    assert_eq!(app.composer_split_count(&id), None);
}

// ── Channel browser ───────────────────────────────────────────

#[test]
fn the_channel_browser_moves_with_up_and_down_and_joins_on_enter() {
    let mut app = setup(&[], &[]);
    feed(&mut app, &[":srv 321 me Channel :Users Name", ":srv 322 me #big 50 :", ":srv 322 me #mid 10 :", ":srv 322 me #small 2 :", ":srv 323 me :End"]);
    app.browse_channels(CONN);
    sent(&mut app);
    app.browser_move(1);
    app.browser_move(1);
    app.browser_move(1);
    assert_eq!(app.browser.selected, 2, "stops at the last row");
    app.browser_move(-1);
    assert!(app.browser_join_selected());
    assert_eq!(sent(&mut app), ["JOIN #mid"]);
    assert!(app.browser_conn.is_none(), "the browser closes");

    // A new filter starts from the top.
    app.browse_channels(CONN);
    app.browser_move(2);
    app.browser_set_query("s");
    assert_eq!(app.browser.selected, 0);
    assert!(app.browser_join_selected());
    assert_eq!(sent(&mut app).last().map(String::as_str), Some("JOIN #small"));
}
