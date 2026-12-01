//! The window against the scripted mock: typing reaches the model's composer,
//! Enter sends, Tab completes without leaving the field, and Cmd/Ctrl+K opens
//! the switcher while the composer has focus.

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ClipboardItem, Entity, ExternalPaths, FileDropEvent, Image, ImageFormat, InputEvent as _, TestAppContext,
    WindowBounds, WindowOptions, point, px, size,
};
use hearth_app::boot::init_ui;
use hearth_app::host::{Boot, Hearth, hearth, host};
use hearth_app::ui::{keys, shell::ChatWindow, welcome::Welcome};
use hearth_model::buffer::BufId;
use hearth_model::mock::MockOptions;
use std::time::Duration;

/// Move the model's clock and the executor's together so the mock's script plays.
fn advance(cx: &mut TestAppContext, window: AnyWindowHandle, ms: i64) {
    for _ in 0..ms / 50 {
        cx.update(|app| {
            hearth(app).update(app, |h, cx| {
                h.app.set_now(h.app.now() + 50);
                h.tick(cx);
            })
        });
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        draw(cx, window);
    }
}

/// A test window only paints when asked; the key bindings and the focused field exist once it has.
fn draw(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
}

fn open() -> (TestAppContext, AnyWindowHandle, BufId) {
    let (cx, window, id, _) = open_with(MockOptions::default());
    (cx, window, id)
}

fn open_empty() -> (TestAppContext, AnyWindowHandle, BufId, Entity<ChatWindow>) {
    let mut cx = TestAppContext::single();
    let (window, chat) = cx.update(|app| {
        init_ui(app);
        keys::init(app);
        Hearth::install(Boot::Mock(MockOptions { empty: true, ..MockOptions::default() }), false, app);
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.)));
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
        gpui_kit::open_window(options, app, |window, cx| cx.new(|cx| ChatWindow::new(window, cx))).unwrap()
    });
    cx.update_window(window, |_, w, _| w.activate_window()).unwrap();
    advance(&mut cx, window, 500);
    (cx, window, BufId::server(""), chat)
}

fn open_with(options: MockOptions) -> (TestAppContext, AnyWindowHandle, BufId, Entity<ChatWindow>) {
    let mut cx = TestAppContext::single();
    let (window, chat) = cx.update(|app| {
        init_ui(app);
        keys::init(app);
        Hearth::install(Boot::Mock(options), false, app);
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.)));
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
        gpui_kit::open_window(options, app, |window, cx| cx.new(|cx| ChatWindow::new(window, cx))).unwrap()
    });
    cx.update_window(window, |_, w, _| w.activate_window()).unwrap();
    advance(&mut cx, window, 4000);
    let id = cx.update(|app| host(app).app.active().cloned().expect("the mock opens a buffer"));
    (cx, window, id, chat)
}

fn draft(cx: &TestAppContext, id: &BufId) -> String {
    cx.update(|app| host(app).app.composer(id).map(|c| c.text.clone()).unwrap_or_default())
}

#[test]
fn typing_and_enter_send_through_the_model() {
    let (mut cx, window, id) = open();
    cx.simulate_input(window, "hello from a test");
    assert_eq!(draft(&cx, &id), "hello from a test");

    cx.simulate_keystrokes(window, "enter");
    advance(&mut cx, window, 500);
    assert_eq!(draft(&cx, &id), "", "a sent draft is cleared");
    let sent = cx.update(|app| host(app).app.buffer(&id).is_some_and(|b| b.lines().iter().any(|l| l.is_self && l.text == "hello from a test")));
    assert!(sent, "the line shows in the buffer");
}

#[test]
fn tab_completes_a_command_and_keeps_the_focus() {
    let (mut cx, window, id) = open();
    cx.simulate_input(window, "/jo");
    cx.simulate_keystrokes(window, "tab");
    assert!(draft(&cx, &id).starts_with("/join"), "Tab completed the command, got {:?}", draft(&cx, &id));
    cx.simulate_input(window, "x");
    assert!(draft(&cx, &id).contains('x'), "the field still takes typing");
}

#[test]
fn the_switcher_opens_from_the_composer() {
    let (mut cx, window, _) = open();
    let key = if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" };
    cx.simulate_keystrokes(window, key);
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| host(app).app.switcher.is_some()));
    cx.simulate_keystrokes(window, "escape");
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| host(app).app.switcher.is_none()), "Escape closes it again");
}

#[test]
fn only_windows_and_linux_close_a_buffer_with_the_primary_w() {
    let (cx, _, _) = open();
    let keys: Vec<String> = cx.update(|app| {
        let bindings = app.key_bindings();
        let bindings = bindings.borrow();
        bindings
            .bindings()
            .filter(|b| b.action().name().ends_with("CloseBuffer"))
            .flat_map(|b| {
                b.keystrokes().iter().map(|k| {
                    let (m, key) = (&k.inner().modifiers, &k.inner().key);
                    [(m.platform, "cmd-"), (m.control, "ctrl-"), (m.alt, "alt-"), (m.shift, "shift-")].iter().filter(|x| x.0).map(|x| x.1).collect::<String>()
                        + key
                })
            })
            .collect()
    });
    // macOS keeps Cmd+W for the window menu's Close, and closes buffers with Cmd+Shift+W.
    assert_eq!(keys.iter().any(|k| k == &primary("w")), !cfg!(target_os = "macos"), "{keys:?}");
    assert!(keys.iter().any(|k| k == &primary("shift-w")), "{keys:?}");
}

fn primary(key: &str) -> String {
    format!("{}-{key}", if cfg!(target_os = "macos") { "cmd" } else { "ctrl" })
}

fn rows(cx: &TestAppContext, chat: &Entity<ChatWindow>) -> usize {
    cx.update(|app| chat.read(app).visible_rows(app))
}

fn filter_of(cx: &TestAppContext, chat: &Entity<ChatWindow>) -> Option<String> {
    cx.update(|app| chat.read(app).message_filter(app))
}

#[test]
fn the_primary_f_filters_the_open_buffer_in_place() {
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let all = rows(&cx, &chat);
    assert!(all > 10, "the mock buffer has a conversation");
    assert_eq!(filter_of(&cx, &chat), None);

    cx.simulate_keystrokes(window, &primary("f"));
    advance(&mut cx, window, 100);
    assert_eq!(filter_of(&cx, &chat), Some(String::new()), "the filter box opened");
    assert!(cx.update(|app| !host(app).app.search_panel.open), "Cmd/Ctrl+F is the in-place filter, not the search panel");

    // The box has the focus, so typing narrows the rows.
    cx.simulate_input(window, "oskar");
    advance(&mut cx, window, 100);
    assert_eq!(filter_of(&cx, &chat).as_deref(), Some("oskar"));
    let some = rows(&cx, &chat);
    assert!(some > 0 && some < all, "the rows narrowed from {all} to {some}");
    assert_eq!(draft(&cx, &id), "", "typing did not reach the composer");
    cx.simulate_input(window, " no-such-word");
    advance(&mut cx, window, 100);
    assert_eq!(rows(&cx, &chat), 0);

    // Escape closes the filter, shows every row again and hands the keyboard back to the composer.
    cx.simulate_keystrokes(window, "escape");
    advance(&mut cx, window, 100);
    assert_eq!(filter_of(&cx, &chat), None);
    assert_eq!(rows(&cx, &chat), all);
    cx.simulate_input(window, "back");
    assert_eq!(draft(&cx, &id), "back");
}

#[test]
fn the_filter_clears_when_the_buffer_changes_and_search_stays_global() {
    let (mut cx, window, _, chat) = open_with(MockOptions::default());
    cx.simulate_keystrokes(window, &primary("f"));
    advance(&mut cx, window, 100);
    cx.simulate_input(window, "oskar");
    advance(&mut cx, window, 100);
    assert_eq!(filter_of(&cx, &chat).as_deref(), Some("oskar"));

    cx.simulate_keystrokes(window, "alt-down");
    advance(&mut cx, window, 200);
    assert_eq!(filter_of(&cx, &chat), None, "another buffer starts unfiltered");

    cx.simulate_keystrokes(window, &primary("shift-f"));
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| host(app).app.search_panel.open), "Cmd/Ctrl+Shift+F is the global search");
}

fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("hearth-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn dropping_a_file_on_the_window_uploads_it_into_the_composer() {
    let (mut cx, window, id, _) = open_with(MockOptions::default());
    assert!(cx.update(|app| host(app).app.can_upload(&id)), "the mock's soju advertises a file host");
    let path = temp_file("notes.txt", b"hello");
    let at = point(px(700.), px(400.));
    let drop = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, w, cx| {
            let paths = || ExternalPaths([path.clone()].into_iter().collect());
            w.dispatch_event(FileDropEvent::Entered { position: at, paths: paths() }.to_platform_input(), cx);
            w.dispatch_event(FileDropEvent::Submit { position: at }.to_platform_input(), cx);
            w.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
            w.dispatch_event(FileDropEvent::Ended.to_platform_input(), cx);
        })
        .unwrap();
    };
    drop(&mut cx);
    advance(&mut cx, window, 500);
    assert_eq!(draft(&cx, &id), "https://files.hearth.example/uploads/mock/notes.txt");
    assert_eq!(cx.update(|app| host(app).app.composer(&id).map_or(9, |c| c.uploading)), 0);
}

#[test]
fn pasting_a_picture_uploads_it_and_text_still_pastes() {
    let (mut cx, window, id, _) = open_with(MockOptions::default());
    cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, vec![0x89, b'P', b'N', b'G'])));
    cx.simulate_keystrokes(window, &primary("v"));
    advance(&mut cx, window, 500);
    assert_eq!(draft(&cx, &id), "https://files.hearth.example/uploads/mock/pasted.png");

    cx.simulate_keystrokes(window, &primary("a"));
    cx.simulate_keystrokes(window, "backspace");
    cx.write_to_clipboard(ClipboardItem::new_string("plain words".into()));
    cx.simulate_keystrokes(window, &primary("v"));
    advance(&mut cx, window, 200);
    assert_eq!(draft(&cx, &id), "plain words", "text is the field's own paste");
}

#[test]
fn the_paperclip_picker_uploads_the_chosen_files() {
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let (a, b) = (temp_file("a.png", b"a"), temp_file("b.pdf", b"b"));
    cx.update_window(window, |_, w, cx| chat.update(cx, |c: &mut ChatWindow, cx| c.attach_file(w, cx))).unwrap();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.multiple && !options.directories);
        Some(vec![a.clone(), b.clone()])
    });
    advance(&mut cx, window, 500);
    let text = draft(&cx, &id);
    assert!(text.contains("uploads/mock/a.png") && text.contains("uploads/mock/b.pdf"), "got {text:?}");
}

fn step(cx: &TestAppContext, chat: &Entity<ChatWindow>) -> Option<&'static str> {
    cx.update(|app| chat.read(app).welcome().map(|w| w.read(app).step_label()))
}

fn welcome<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    chat: &Entity<ChatWindow>,
    f: impl FnOnce(&mut Welcome, &mut gpui_kit::Window, &mut gpui_kit::Context<Welcome>) -> R,
) -> R {
    let w = cx.update(|app| chat.read(app).welcome()).expect("the first-run flow is showing");
    cx.update_window(window, |_, win, app| w.update(app, |w, cx| f(w, win, cx))).unwrap()
}

/// From an empty config: choose a network, give a nickname, skip the account and channels, watch it
/// connect, and arrive in the main window.
#[test]
fn first_run_goes_from_an_empty_config_to_the_main_window() {
    let (mut cx, window, _, chat) = open_empty();
    assert!(cx.update(|app| host(app).app.welcoming()));
    assert_eq!(step(&cx, &chat), Some("Network"), "it starts by asking for a network");

    welcome(&mut cx, window, &chat, |w, win, cx| w.pick_network("libera", win, cx));
    advance(&mut cx, window, 100);
    assert_eq!(step(&cx, &chat), Some("Nickname"));

    // The nickname field has the focus: a bad nick explains itself and stays, a good one moves on.
    cx.simulate_input(window, "9lives");
    cx.simulate_keystrokes(window, "enter");
    advance(&mut cx, window, 100);
    assert_eq!(step(&cx, &chat), Some("Nickname"), "a nick cannot start with a digit");
    cx.simulate_keystrokes(window, &primary("a"));
    cx.simulate_keystrokes(window, "backspace");
    cx.simulate_input(window, "newcomer");
    cx.simulate_keystrokes(window, "enter");
    advance(&mut cx, window, 100);
    assert_eq!(step(&cx, &chat), Some("Account"), "Libera offers an optional account");
    // The account fields are hidden until “I have an account” is on, so Continue is the button.
    welcome(&mut cx, window, &chat, |w, win, cx| w.submit(win, cx));
    advance(&mut cx, window, 100);
    assert_eq!(step(&cx, &chat), Some("Channels"));
    cx.simulate_keystrokes(window, "enter");
    advance(&mut cx, window, 100);
    assert_eq!(step(&cx, &chat), Some("Connect"));
    // The mock saves at once, so the attempt is already past "saving".
    assert_eq!(cx.update(|app| host(app).app.welcome_status()), "connecting");

    advance(&mut cx, window, 4000);
    assert_eq!(cx.update(|app| host(app).app.welcome_status()), "connected");
    assert!(cx.update(|app| host(app).app.welcome.failure.is_none()));

    // "Start chatting" is the card's button; it ends the flow and the main window takes over.
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.welcome_done())));
    advance(&mut cx, window, 200);
    assert!(cx.update(|app| !host(app).app.welcoming()));
    assert!(chat.read_with(&cx, |c, _| c.welcome().is_none()), "the flow is gone");
    let active = cx.update(|app| host(app).app.active().cloned());
    assert!(active.is_some(), "a buffer is open: the new network's server buffer");
    assert_eq!(cx.update(|app| host(app).app.servers.len()), 1, "the server was saved");
}

#[test]
fn first_run_explains_an_unreachable_host() {
    let (mut cx, window, _, chat) = open_empty();
    welcome(&mut cx, window, &chat, |w, win, cx| w.pick_network("custom", win, cx));
    welcome(&mut cx, window, &chat, |w, win, cx| w.preview("connect", win, cx));
    advance(&mut cx, window, 100);
    // The mock fails any host that contains "nowhere" at lookup.
    cx.update(|app| {
        hearth(app).update(app, |h, cx| {
            h.act(cx, |a| {
                let mut s =
                    hearth_model::types::ServerConfig { host: "irc.nowhere.invalid".into(), port: 6697, tls: true, nick: "ember".into(), ..Default::default() };
                s.name = "Nowhere".into();
                a.welcome_connect(Some(s))
            })
        })
    });
    advance(&mut cx, window, 4000);
    let friendly = cx.update(|app| host(app).app.welcome_friendly());
    assert!(friendly.is_some(), "the failure is explained in plain language");
    assert_eq!(step(&cx, &chat), Some("Connect"));
}

#[test]
fn lines_arriving_while_the_newest_are_on_screen_are_read_but_not_when_the_window_is_in_the_background() {
    use hearth_model::types::IrcEvent;
    let (mut cx, window, id, _) = open_with(MockOptions::default());
    let unread = |cx: &TestAppContext| cx.update(|app| host(app).app.summary(&id).unread);
    let say = |cx: &mut TestAppContext, text: &str| {
        let (conn, line) = (id.conn.clone(), format!(":mira!m@h PRIVMSG #hearth :{text}"));
        cx.update(|app| {
            hearth(app).update(app, |h, cx| {
                let msg = hearth_model::testing::parse(&line);
                h.act(cx, |a| a.handle_events(&[IrcEvent::Message { conn, msg }]));
            })
        });
    };
    assert_eq!(unread(&cx), 0);
    say(&mut cx, "one");
    advance(&mut cx, window, 100);
    assert_eq!(unread(&cx), 0, "read as it arrived: the buffer is open, in front and at the bottom");

    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.set_focused(false))));
    say(&mut cx, "two");
    advance(&mut cx, window, 100);
    assert_eq!(unread(&cx), 1, "unread while the window is away");

    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.set_focused(true))));
    cx.update_window(window, |_, w, _| w.activate_window()).unwrap();
    // Coming back shows the newest lines again, which reads them.
    say(&mut cx, "three");
    advance(&mut cx, window, 100);
    assert_eq!(unread(&cx), 0);
}

#[test]
fn up_and_down_recall_what_was_sent() {
    let (mut cx, window, id, _) = open_with(MockOptions::default());
    for line in ["first", "second"] {
        cx.simulate_input(window, line);
        cx.simulate_keystrokes(window, "enter");
        advance(&mut cx, window, 100);
    }
    cx.simulate_keystrokes(window, "up");
    assert_eq!(draft(&cx, &id), "second");
    cx.simulate_keystrokes(window, "up");
    assert_eq!(draft(&cx, &id), "first");
    cx.simulate_keystrokes(window, "down");
    assert_eq!(draft(&cx, &id), "second");
    cx.simulate_keystrokes(window, "down");
    assert_eq!(draft(&cx, &id), "", "past the newest is the empty box again");
}

#[test]
fn typing_with_nothing_focused_lands_in_the_composer() {
    let (mut cx, window, id, _) = open_with(MockOptions::default());
    cx.update_window(window, |_, w, cx| w.blur(cx)).unwrap();
    draw(&mut cx, window);
    cx.simulate_input(window, "hi");
    assert_eq!(draft(&cx, &id), "hi");
}

#[test]
fn the_nickname_buttons_command_puts_the_nick_change_in_the_box() {
    let (mut cx, window, id, _) = open_with(MockOptions::default());
    let nick = cx.update(|app| host(app).app.conn(&id.conn).map(|c| c.nick.clone())).unwrap();
    // The button calls this and focuses the box.
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.composer_prompt_nick(&id))));
    advance(&mut cx, window, 50);
    assert_eq!(draft(&cx, &id), format!("/nick {nick}"));
}

/// `#stress` has about 10k lines and 5k members. Frame cost should not grow with them:
/// run with `cargo test -p hearth-app --release --test host_mock -- --ignored --nocapture`.
#[test]
#[ignore = "timing; run by hand in release mode"]
fn stress_frames_stay_cheap() {
    use hearth_model::mock::Stress;
    let (mut cx, window, _, chat) = open_with(MockOptions { stress: Stress::On, ..MockOptions::default() });
    let started = std::time::Instant::now();
    let frames = 60;
    for i in 0..frames {
        // Scrolling changes what is visible every frame, which is the costly case.
        cx.update(|app| chat.update(app, |c, cx| c.scroll_messages_up(10 + i * 40, cx)));
        draw(&mut cx, window);
    }
    let per = started.elapsed() / frames as u32;
    eprintln!("frame while scrolling 10k lines: {per:?}");
    assert!(per < Duration::from_millis(30), "a frame took {per:?}");
}

#[test]
fn typing_rebuilds_the_composer_and_nothing_else() {
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let rebuilds = |cx: &TestAppContext| cx.update(|app| chat.read(app).rebuilds());
    // The first key also tells the channel we are typing, which goes out over the connection.
    cx.simulate_input(window, "h");
    advance(&mut cx, window, 100);
    let before = rebuilds(&cx);
    assert!(before.chrome > 0 && before.messages > 0 && before.members > 0, "everything was built once: {before:?}");

    for key in "ello there".chars() {
        cx.simulate_input(window, &key.to_string());
        draw(&mut cx, window);
    }
    cx.simulate_keystrokes(window, "left left");
    draw(&mut cx, window);
    assert_eq!(draft(&cx, &id), "hello there");
    let typed = rebuilds(&cx);
    assert!(typed.composer >= before.composer + 10, "the composer follows every key: {typed:?}");
    assert_eq!(
        (typed.chrome, typed.messages, typed.members),
        (before.chrome, before.messages, before.members),
        "the rest of the window has nothing new to show"
    );

    // A line arriving is for the sidebar and the messages, not the member list.
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |app| app.say(&id, hearth_model::types::LineType::Info, "a note"))));
    draw(&mut cx, window);
    let said = rebuilds(&cx);
    assert!(said.chrome > typed.chrome && said.messages > typed.messages, "{said:?}");
    assert_eq!(said.members, typed.members);
    assert_eq!(draft(&cx, &id), "hello there", "and the draft is as it was");
}

#[test]
fn the_member_list_follows_the_find_text_not_the_fields_cursor() {
    use hearth_model::mock::Stress;
    use std::cell::Cell;
    use std::rc::Rc;
    // `#stress` has enough members for the find field to show.
    let (mut cx, window, _, chat) = open_with(MockOptions { stress: Stress::On, ..MockOptions::default() });
    let field = cx.update(|app| chat.read(app).member_filter());
    let notified = Rc::new(Cell::new(0));
    let _watch = cx.update(|app| {
        let n = notified.clone();
        app.observe(&chat, move |_, _| n.set(n.get() + 1))
    });
    cx.update_window(window, |_, window, cx| field.update(cx, |s, cx| s.focus(window, cx))).unwrap();
    cx.run_until_parked();
    draw(&mut cx, window);
    let (quiet, built) = (notified.get(), cx.update(|app| chat.read(app).rebuilds().members));

    // What the field does for each blink of its cursor.
    for _ in 0..5 {
        cx.update(|app| field.update(app, |_, cx| cx.notify()));
        cx.run_until_parked();
        draw(&mut cx, window);
    }
    assert_eq!(notified.get(), quiet, "a blink is not news for the window");

    cx.simulate_input(window, "zz");
    cx.run_until_parked();
    draw(&mut cx, window);
    assert_eq!(cx.update(|app| field.read(app).value().to_string()), "zz");
    assert!(notified.get() > quiet, "new find text is");
    assert_eq!(cx.update(|app| chat.read(app).rebuilds().members), built + 2, "and the rows were narrowed for each key");
}

#[test]
fn the_channel_browsers_sort_buttons_reverse_on_a_second_click() {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    use hearth_model::mock::View;
    use hearth_model::panels::ChannelSort;
    let (mut cx, window, _, _) = open_with(MockOptions { view: Some(View::Channels), ..MockOptions::default() });
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, &cx);
    let mut click = |cx: &mut TestAppContext, x: f32| {
        let position = point(px(x), px(164.));
        vcx.simulate_event(MouseDownEvent { button: MouseButton::Left, position, modifiers: Modifiers::default(), click_count: 1, first_mouse: false });
        vcx.simulate_event(MouseUpEvent { button: MouseButton::Left, position, modifiers: Modifiers::default(), click_count: 1 });
        advance(cx, window, 100);
    };
    let state = |cx: &TestAppContext| {
        cx.update(|app| {
            let a = &host(app).app;
            let first = a.browser_view().and_then(|v| v.items.first().map(|c| c.name.clone())).unwrap_or_default();
            (a.browser.sort, a.browser.descending, first)
        })
    };
    // The buttons sit right of the filter field: "Most users", then "Name".
    let (users, name) = (856., 929.);
    assert_eq!(state(&cx), (ChannelSort::Users, true, "#libera".into()));
    click(&mut cx, users);
    assert_eq!(state(&cx), (ChannelSort::Users, false, "#hearth".into()), "the button already chosen turns the order round");
    click(&mut cx, name);
    assert_eq!(state(&cx), (ChannelSort::Name, false, "#hearth".into()));
    click(&mut cx, name);
    assert_eq!(state(&cx), (ChannelSort::Name, true, "#rust".into()));
}

/// Typing in `#stress` (10k lines, 5k members) should cost the same as typing anywhere:
/// run with `cargo test -p hearth-app --test host_mock stress_typing -- --ignored --nocapture`.
#[test]
#[ignore = "timing; run by hand"]
fn stress_typing_stays_cheap() {
    use hearth_model::mock::Stress;
    let (mut cx, window, id, _) = open_with(MockOptions { stress: Stress::On, ..MockOptions::default() });
    let keys = 60;
    let started = std::time::Instant::now();
    for _ in 0..keys {
        cx.simulate_input(window, "x");
        draw(&mut cx, window);
    }
    let per = started.elapsed() / keys;
    assert_eq!(draft(&cx, &id).len(), keys as usize);
    eprintln!("keystroke and frame in #stress: {per:?}");
}

#[test]
fn dragging_across_messages_selects_their_text_and_the_primary_c_copies_it() {
    use gpui_kit::base::TextSelection;
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    use hearth_model::types::LineType;
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    // A selection in the draft from before the drag gives way to the chat's.
    cx.simulate_input(window, "draft");
    cx.simulate_keystrokes(window, &primary("a"));
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, &cx);
    let (from, to) = (point(px(420.), px(200.)), point(px(1000.), px(560.)));
    vcx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: from, modifiers: Modifiers::default(), click_count: 1, first_mouse: false });
    for step in 1..=8 {
        let at = from + (to - from) * (step as f32 / 8.);
        vcx.simulate_event(MouseMoveEvent { position: at, pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() });
        draw(&mut cx, window);
    }
    vcx.simulate_event(MouseUpEvent { button: MouseButton::Left, position: to, modifiers: Modifiers::default(), click_count: 1 });
    draw(&mut cx, window);

    let selected = cx.update_window(window, |_, w, cx| TextSelection::selected_text(w, cx)).unwrap();
    assert!(selected.lines().count() > 1, "the drag spans several messages, got {selected:?}");

    cx.simulate_keystrokes(window, &primary("c"));
    let copied = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
    assert_eq!(copied, selected.trim());
    // Across messages each keeps who said it and when.
    let said = copied.lines().filter(|l| l.starts_with('[') && l.contains("] <") && l.contains("> ")).count();
    assert!(said > 1, "nick and time on each message, got {copied:?}");

    // Within one message the text copies as it is: drag along the last text line of a plain message on screen.
    let list = cx.update(|app| chat.read(app).message_list());
    cx.update(|app| chat.update(app, |c, cx| c.scroll_messages_up(15, cx)));
    draw(&mut cx, window);
    let row = cx.update(|app| {
        let b = host(app).app.buffer(&id).unwrap();
        b.lines()
            .iter()
            .rev()
            .filter(|l| l.kind == LineType::Privmsg && l.text.len() > 30 && !l.text.contains("://") && l.reactions.is_empty() && l.reply_to.is_none())
            .find_map(|l| {
                let bounds = list.read(app).item_bounds(list.read(app).item_of(l.id, app)?)?;
                (bounds.top() > px(80.) && bounds.bottom() < px(700.)).then_some(bounds)
            })
    });
    let row = row.expect("a plain message on screen");
    let y = row.bottom() - px(14.);
    let (a, b) = (point(row.left() + px(90.), y), point(row.left() + px(200.), y));
    vcx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: a, modifiers: Modifiers::default(), click_count: 1, first_mouse: false });
    for step in 1..=4 {
        let at = a + (b - a) * (step as f32 / 4.);
        vcx.simulate_event(MouseMoveEvent { position: at, pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() });
        draw(&mut cx, window);
    }
    vcx.simulate_event(MouseUpEvent { button: MouseButton::Left, position: b, modifiers: Modifiers::default(), click_count: 1 });
    draw(&mut cx, window);
    let within = cx.update_window(window, |_, w, cx| TextSelection::selected_text(w, cx)).unwrap();
    assert!(!within.is_empty() && !within.contains('\n') && !within.starts_with('['), "a part of one message, got {within:?}");

    // One made in the draft after it is the one copied.
    cx.simulate_keystrokes(window, &primary("a"));
    cx.simulate_keystrokes(window, &primary("c"));
    assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("draft"));

    // A plain click selects nothing, so a click on a link still opens it.
    vcx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: from, modifiers: Modifiers::default(), click_count: 1, first_mouse: false });
    vcx.simulate_event(MouseUpEvent { button: MouseButton::Left, position: from, modifiers: Modifiers::default(), click_count: 1 });
    draw(&mut cx, window);
    let after = cx.update_window(window, |_, w, cx| TextSelection::selected_text(w, cx)).unwrap();
    assert_eq!(after, "", "a click clears the selection without starting one");
}

fn active(cx: &TestAppContext) -> Option<BufId> {
    cx.update(|app| host(app).app.active().cloned())
}

#[test]
fn ctrl_tab_back_and_the_sidebar_toggle_reach_the_model_from_the_composer() {
    let (mut cx, window, first, _) = open_with(MockOptions::default());
    cx.simulate_keystrokes(window, "alt-down");
    advance(&mut cx, window, 100);
    let second = active(&cx).unwrap();
    assert_ne!(second, first);

    cx.simulate_keystrokes(window, "ctrl-tab");
    advance(&mut cx, window, 100);
    assert_eq!(active(&cx), Some(first.clone()), "Ctrl+Tab goes to the buffer used before");

    let back = if cfg!(target_os = "macos") { "cmd-[" } else { "alt-left" };
    cx.simulate_keystrokes(window, back);
    advance(&mut cx, window, 100);
    assert_eq!(active(&cx), Some(second));

    let shown = |cx: &TestAppContext| cx.update(|app| host(app).app.settings.show_sidebar);
    assert!(shown(&cx));
    cx.simulate_keystrokes(window, &primary("shift-d"));
    advance(&mut cx, window, 100);
    assert!(!shown(&cx));
}

#[test]
fn the_primary_b_i_and_u_put_formatting_codes_around_the_selection() {
    let (mut cx, window, id) = open();
    cx.simulate_input(window, "hi");
    cx.simulate_keystrokes(window, &primary("a"));
    cx.simulate_keystrokes(window, &primary("b"));
    advance(&mut cx, window, 100);
    assert_eq!(draft(&cx, &id), "\x02hi\x02");
    cx.simulate_keystrokes(window, &primary("u"));
    cx.simulate_input(window, "x");
    advance(&mut cx, window, 100);
    assert_eq!(draft(&cx, &id), "\x02hi\x02\x1fx\x1f");
}

#[test]
fn the_channel_browser_moves_with_the_arrows_and_joins_on_enter() {
    use hearth_model::mock::View;
    let (mut cx, window, _, _) = open_with(MockOptions { view: Some(View::Channels), ..MockOptions::default() });
    let pick = |cx: &TestAppContext| {
        cx.update(|app| {
            let a = &host(app).app;
            a.browser_view().and_then(|v| v.items.get(a.browser.selected).map(|c| c.name.clone()))
        })
    };
    let first = pick(&cx).expect("the mock lists channels");
    cx.simulate_keystrokes(window, "down");
    advance(&mut cx, window, 100);
    let second = pick(&cx).unwrap();
    assert_ne!(second, first);
    cx.simulate_keystrokes(window, "down up");
    advance(&mut cx, window, 100);
    assert_eq!(pick(&cx), Some(second.clone()), "down then up: back on the second row");
    cx.simulate_keystrokes(window, "enter");
    advance(&mut cx, window, 1000);
    assert!(cx.update(|app| host(app).app.browser_conn.is_none()), "Enter closes the browser");
    // Which channel it joins is the model's part (tests/channel_ux.rs); the mock does not answer the JOIN.
}

#[test]
fn clicking_a_notification_opens_the_buffer_it_was_about() {
    use hearth_model::Effect;
    use hearth_model::effect::NotifyTarget;
    let (mut cx, window, _) = open();
    let active = |cx: &mut TestAppContext| cx.update(|app| host(app).app.active().cloned());
    let before = active(&mut cx).unwrap();
    let other = cx.update(|app| host(app).app.all_buffer_ids().into_iter().find(|b| *b != before && !b.is_server()).expect("another buffer"));
    cx.update(|app| {
        hearth(app).update(app, |h, cx| {
            let target = NotifyTarget { buf: other.clone(), time: h.app.now(), msgid: None };
            h.emit(Effect::Notify { title: "ann".into(), body: "hi".into(), target: Some(target) }, cx);
            h.emit(Effect::Notify { title: "server".into(), body: "no target".into(), target: None }, cx);
            // The second notification has no target: clicking it changes nothing.
            h.notification_clicked(h.last_notification_tag(), cx);
        })
    });
    assert_eq!(active(&mut cx), Some(before));
    cx.update(|app| hearth(app).update(app, |h, cx| h.notification_clicked(h.last_notification_tag() - 1, cx)));
    assert_eq!(active(&mut cx), Some(other));
    draw(&mut cx, window);
}

#[test]
fn the_window_title_follows_the_open_buffer() {
    let (mut cx, window, id) = open();
    let title = |cx: &mut TestAppContext| gpui_kit::VisualTestContext::from_window(window, cx).window_title().unwrap_or_default();
    let expected = cx.update(|app| host(app).app.window_title());
    assert!(expected.contains(&cx.update(|app| host(app).app.buffer(&id).unwrap().name.clone())), "{expected}");
    assert_eq!(title(&mut cx), expected);
    let other = cx.update(|app| host(app).app.all_buffer_ids().into_iter().find(|b| *b != id && !b.is_server()).unwrap());
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.open(&other))));
    cx.run_until_parked();
    let name = cx.update(|app| host(app).app.buffer(&other).unwrap().name.clone());
    assert!(title(&mut cx).contains(&name), "{} should name {name}", title(&mut cx));
}

#[test]
fn check_for_updates_from_the_menu_opens_general_settings_and_checks() {
    use hearth_app::host::updates::UpdatePhase;
    let (cx, _window, _) = open();
    cx.update(|app| hearth(app).update(app, |h, cx| h.check_for_update_from_menu(cx)));
    cx.update(|app| {
        let h = host(app);
        assert_eq!(h.app.settings_open.as_ref().map(|s| s.tab.as_str()), Some("general"));
        assert_eq!(h.updates.phase, UpdatePhase::Checking);
    });
}

#[test]
fn a_window_reopened_from_the_tray_keeps_the_open_buffer_and_panel() {
    // Windows and Linux close the window to the tray and open a new one on Show; what the
    // user had open lives in the model, so the new window finds it there.
    let (mut cx, window, id) = open();
    let other = cx.update(|app| host(app).app.all_buffer_ids().into_iter().find(|b| *b != id && !b.is_server()).unwrap());
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.open(&other))));
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.open_settings("appearance", None))));
    draw(&mut cx, window);
    cx.update_window(window, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    assert!(cx.update(|app| app.windows().is_empty()));

    let window = cx.update(|app| {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.)));
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
        gpui_kit::open_window(options, app, |window, cx| cx.new(|cx| ChatWindow::new(window, cx))).unwrap().0
    });
    advance(&mut cx, window, 200);
    cx.update(|app| {
        let a = &host(app).app;
        assert_eq!(a.active(), Some(&other));
        assert_eq!(a.settings_open.as_ref().map(|s| s.tab.as_str()), Some("appearance"));
    });
    let shown = cx.update_window(window, |_, w, cx| gpui_kit::component::WindowExt::has_active_dialog(w, cx)).unwrap();
    assert!(shown, "the new window shows the settings again");
}

/// A row measured below the viewport (in the overdraw band) that grows, here by a reaction, is
/// measured again: the list's layout follows the new height instead of keeping the old one.
#[test]
fn a_measured_row_that_grows_off_screen_is_measured_again() {
    use hearth_model::types::{IrcEvent, LineType};
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let list = cx.update(|app| chat.read(app).message_list());
    cx.update(|app| chat.update(app, |c, cx| c.scroll_messages_up(60, cx)));
    draw(&mut cx, window);
    draw(&mut cx, window);
    // A message with a msgid that the list measured but does not show.
    let found = cx.update(|app| {
        let b = host(app).app.buffer(&id).unwrap();
        b.lines().iter().rev().filter(|l| l.kind == LineType::Privmsg && l.reactions.is_empty()).find_map(|l| {
            let msgid = l.msgid.clone()?;
            let ix = list.read(app).item_of(l.id, app)?;
            let bounds = list.read(app).item_bounds(ix)?;
            (bounds.top() > px(800.) && ix + 2 < list.read(app).row_count()).then_some((msgid, ix, bounds.size.height))
        })
    });
    let (msgid, ix, before) = found.expect("a measured message below the viewport");
    let (conn, line) = (id.conn.clone(), format!("@+draft/react=\u{1f44d};+draft/reply={msgid} :mira!m@h TAGMSG #hearth"));
    cx.update(|app| {
        hearth(app).update(app, |h, cx| {
            let msg = hearth_model::testing::parse(&line);
            h.act(cx, |a| a.handle_events(&[IrcEvent::Message { conn, msg }]));
        })
    });
    advance(&mut cx, window, 100);
    let after = cx.update(|app| list.read(app).item_bounds(ix)).map(|b| b.size.height);
    assert!(after.is_some_and(|h| h > before), "the row grew from {before:?} to {after:?}");
}

#[test]
fn animations_do_not_autoplay_when_the_system_asks_for_reduced_motion() {
    let (mut cx, window, _, chat) = open_with(MockOptions::default());
    let list = cx.update(|app| chat.read(app).message_list());
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.update_settings(|s| s.autoplay_animations = true))));
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| list.read(app).autoplay()), "the setting plays them");
    cx.update(|app| app.set_reduce_motion(true));
    cx.update(|app| hearth(app).update(app, |h, cx| h.act(cx, |a| a.update_settings(|s| s.nick_colors = !s.nick_colors))));
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| !list.read(app).autoplay()), "the system's reduced motion wins");
}

#[test]
fn clicking_a_reply_quote_jumps_to_the_quoted_message() {
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let found = cx.update(|app| {
        let b = host(app).app.buffer(&id)?;
        let reply = b.lines().iter().rev().find(|l| l.reply_to.as_deref().is_some_and(|m| b.find_msgid(m).is_some()))?;
        Some((reply.id, b.find_msgid(reply.reply_to.as_deref()?)?.id))
    });
    let (reply, parent) = found.expect("the mock has a reply to a loaded message");
    let list = cx.update(|app| chat.read(app).message_list());
    let ix = cx.update(|app| list.read(app).item_of(reply, app)).unwrap();
    cx.update(|app| chat.update(app, |c, cx| c.scroll_messages_up(list.read(cx).row_count() - ix, cx)));
    draw(&mut cx, window);
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, &cx);
    let quote = vcx.debug_bounds(format!("quote-{reply}").leak()).expect("the quote is on screen");
    vcx.simulate_click(quote.center(), gpui_kit::Modifiers::default());
    advance(&mut cx, window, 100);
    assert_eq!(cx.update(|app| host(app).app.flash_line()), Some(parent), "the quoted message is shown and highlighted");
}

#[test]
fn page_keys_scroll_the_messages_from_the_composer() {
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let list = cx.update(|app| chat.read(app).message_list());
    let top = |cx: &TestAppContext| cx.update(|app| list.read(app).first_visible());
    let at_end = top(&cx);
    cx.simulate_keystrokes(window, "pageup");
    draw(&mut cx, window);
    let up = top(&cx);
    assert!(up < at_end, "Page Up scrolled from row {at_end} to {up}");
    cx.simulate_keystrokes(window, "pagedown");
    draw(&mut cx, window);
    assert!(top(&cx) > up, "Page Down scrolls back");
    cx.simulate_keystrokes(window, "home");
    draw(&mut cx, window);
    assert_eq!(top(&cx), 0, "Home goes to the oldest line from an empty box");
    cx.simulate_keystrokes(window, "end");
    draw(&mut cx, window);
    assert!(top(&cx) >= at_end, "End returns to the newest");

    // With text in the box Home and End move the caret instead.
    cx.simulate_input(window, "draft");
    cx.simulate_keystrokes(window, "home");
    draw(&mut cx, window);
    assert!(top(&cx) >= at_end, "the list stayed");
    cx.simulate_input(window, ">");
    assert_eq!(draft(&cx, &id), ">draft");
}

#[test]
fn typing_does_not_notify_the_message_list() {
    let (mut cx, window, _, chat) = open_with(MockOptions::default());
    let list = cx.update(|app| chat.read(app).message_list());
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let n = notified.clone();
    let _sub = cx.update(|app| app.observe(&list, move |_, _| n.set(n.get() + 1)));
    cx.simulate_input(window, "hello");
    draw(&mut cx, window);
    assert_eq!(notified.get(), 0, "the composer's revisions leave the list alone");
    cx.simulate_keystrokes(window, "enter");
    advance(&mut cx, window, 300);
    assert!(notified.get() > 0, "a sent line changes it");
}

fn right_click(cx: &mut TestAppContext, window: AnyWindowHandle, position: gpui_kit::Point<gpui_kit::Pixels>) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    vcx.simulate_event(MouseDownEvent { button: MouseButton::Right, position, modifiers: Modifiers::default(), click_count: 1, first_mouse: false });
    vcx.simulate_event(MouseUpEvent { button: MouseButton::Right, position, modifiers: Modifiers::default(), click_count: 1 });
    advance(cx, window, 100);
}

#[test]
fn right_clicking_a_message_opens_its_menu_and_quote_fills_the_composer() {
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let (line, nick) = cx
        .update(|app| {
            let b = host(app).app.buffer(&id)?;
            b.lines().iter().rev().find(|l| l.kind == hearth_model::LineType::Privmsg && !l.is_self && !l.redacted).map(|l| (l.id, l.nick.clone()))
        })
        .expect("the mock has someone else's message");
    let list = cx.update(|app| chat.read(app).message_list());
    let ix = cx.update(|app| list.read(app).item_of(line, app)).unwrap();
    cx.update(|app| chat.update(app, |c, cx| c.scroll_messages_up(list.read(cx).row_count() - ix, cx)));
    draw(&mut cx, window);
    let bounds = gpui_kit::VisualTestContext::from_window(window, &cx).debug_bounds(format!("line-{line}").leak()).expect("the message is on screen");
    // Right of the text, away from the nick (which has its own menu).
    right_click(&mut cx, window, point(bounds.right() - px(60.), bounds.bottom() - px(4.)));
    assert!(cx.update(|app| chat.read(app).popup_open()), "the message menu opened");

    cx.update_window(window, |_, w, app| chat.update(app, |c, cx| c.perform(hearth_app::ui::data::UiAction::Quote(line), w, cx))).unwrap();
    advance(&mut cx, window, 100);
    assert!(draft(&cx, &id).starts_with(&format!("> <{nick}> ")), "got {:?}", draft(&cx, &id));
}

#[test]
fn right_clicking_a_member_opens_the_nick_menu() {
    let (mut cx, window, _, chat) = open_with(MockOptions::default());
    assert!(cx.update(|app| host(app).app.settings.show_members), "the mock shows the member list");
    let nick = cx
        .update(|app| {
            let a = &host(app).app;
            a.member_rows(a.active()?, "").into_iter().find_map(|r| match r {
                hearth_model::panels::MemberRow::Member { member, .. } => Some(member.nick),
                _ => None,
            })
        })
        .expect("members");
    let bounds = gpui_kit::VisualTestContext::from_window(window, &cx).debug_bounds(format!("member-{nick}").leak());
    let bounds = bounds.expect("the member row is tagged and on screen");
    right_click(&mut cx, window, bounds.center());
    assert!(cx.update(|app| chat.read(app).popup_open()), "the nick menu opened");
}

#[test]
fn the_image_viewer_zooms_from_the_keys_copies_and_saves_through_the_host() {
    use gpui_kit::{Image, ImageFormat, ImageSource};
    use hearth_app::ui::data::{ImageView, UiAction};
    use std::sync::Arc;
    let (mut cx, window, _, chat) = open_with(MockOptions::default());
    let png = Arc::new(Image::from_bytes(ImageFormat::Png, vec![0x89, b'P', b'N', b'G', 1, 2, 3]));
    let image = ImageView { src: ImageSource::Image(png), animated: false, still: None, width: 3000., height: 2000. };
    let perform = |cx: &mut TestAppContext, action: UiAction| {
        cx.update_window(window, |_, w, app| chat.update(app, |c, cx| c.perform(action, w, cx))).unwrap();
        advance(cx, window, 100);
    };
    perform(&mut cx, UiAction::OpenImage { url: "https://example.com/pics/cat.png?x=1".into(), image });
    let lightbox = cx.update(|app| chat.read(app).lightbox()).expect("the viewer is open");
    let zoom = |cx: &TestAppContext| cx.update(|app| lightbox.read(app).zoom());
    assert!(zoom(&cx).fitted());

    // The viewer has the keyboard: + zooms in a step, 1 is actual size, 0 fits again.
    cx.simulate_keystrokes(window, "+");
    draw(&mut cx, window);
    let stepped = zoom(&cx).scale.expect("zoomed in");
    cx.simulate_keystrokes(window, "1");
    draw(&mut cx, window);
    assert_eq!(zoom(&cx).scale, Some(1.), "after a step to {stepped}");
    cx.simulate_keystrokes(window, "-");
    draw(&mut cx, window);
    assert!(zoom(&cx).scale.unwrap() < 1.);
    cx.simulate_keystrokes(window, "0");
    draw(&mut cx, window);
    assert!(zoom(&cx).fitted());

    perform(&mut cx, UiAction::CopyImage);
    let copied = cx.read_from_clipboard().and_then(|c| c.entries().first().cloned());
    assert!(matches!(copied, Some(gpui_kit::ClipboardEntry::Image(ref i)) if i.bytes.len() == 7), "{copied:?}");

    perform(&mut cx, UiAction::SaveImage);
    assert!(cx.did_prompt_for_new_path(), "a save dialog was shown");
    cx.simulate_new_path_selection(|dir| Some(dir.join("cat.png")));
    advance(&mut cx, window, 100);
    let toasts: Vec<String> = cx.update(|app| host(app).app.toasts.iter().map(|t| t.text.clone()).collect());
    assert!(toasts.iter().any(|t| t.starts_with("Saved to ") && t.ends_with("cat.png")), "{toasts:?}");

    cx.simulate_keystrokes(window, "escape");
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| chat.read(app).lightbox().is_none()), "Escape closes the viewer");
}

#[test]
fn the_primary_shift_a_lists_mentions_and_a_click_jumps_to_one() {
    let (mut cx, window, _, _) = open_with(MockOptions::default());
    let first = cx.update(|app| host(app).app.mentions().into_iter().next()).expect("the mock mentions us");
    cx.simulate_keystrokes(window, &primary("shift-a"));
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| host(app).app.mentions_open), "the panel opened");

    let mut vcx = gpui_kit::VisualTestContext::from_window(window, &cx);
    let row = vcx.debug_bounds("mention-0").expect("the newest mention is listed");
    vcx.simulate_click(row.center(), gpui_kit::Modifiers::default());
    advance(&mut cx, window, 300);
    assert!(cx.update(|app| !host(app).app.mentions_open), "the panel closed");
    assert_eq!(active(&cx), Some(first.buf.clone()), "its buffer opened");
    let focus =
        cx.update(|app| host(app).app.buffer(&first.buf).and_then(|b| b.focus.clone()).map(|f| f.time).or(host(app).app.flash_line().map(|_| first.time)));
    assert_eq!(focus, Some(first.time), "at the message");
}

#[test]
fn the_header_info_button_swaps_the_member_list_for_the_channel_info() {
    let (mut cx, window, id, _) = open_with(MockOptions::default());
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, &cx);
    assert!(vcx.debug_bounds("channel-info").is_none());
    let button = vcx.debug_bounds("header-info").expect("channels have an info button");
    vcx.simulate_click(button.center(), gpui_kit::Modifiers::default());
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| host(app).app.channel_info_open));
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, &cx);
    assert!(vcx.debug_bounds("channel-info").is_some(), "the drawer is drawn");
    let details = cx.update(|app| host(app).app.channel_details(&id)).expect("the mock opens a channel");
    assert!(details.members > 0 && !details.topic.is_empty());

    // The member toggle brings the list back.
    cx.simulate_keystrokes(window, &primary("shift-m"));
    advance(&mut cx, window, 100);
    assert!(cx.update(|app| !host(app).app.channel_info_open && host(app).app.settings.show_members));
}

fn click_at(cx: &mut TestAppContext, window: AnyWindowHandle, selector: &'static str) {
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    let at = vcx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is on screen"));
    vcx.simulate_click(at.center(), gpui_kit::Modifiers::default());
    advance(cx, window, 100);
}

#[test]
fn the_composer_pickers_insert_an_emoji_and_a_colour_code() {
    let (mut cx, window, id) = open();
    cx.simulate_input(window, "hi ");
    click_at(&mut cx, window, "emoji-btn");
    click_at(&mut cx, window, "emoji-0");
    let first = hearth_model::emoji::search_emoji("", 1)[0].ch;
    assert_eq!(draft(&cx, &id), format!("hi {first}"));

    click_at(&mut cx, window, "color-btn");
    click_at(&mut cx, window, "color-4");
    assert_eq!(draft(&cx, &id), format!("hi {first}\x0304"), "red starts at the caret");
}

#[test]
fn more_reactions_opens_the_picker_and_a_pick_reacts_and_closes_it() {
    use hearth_app::ui::data::UiAction;
    let (mut cx, window, id, chat) = open_with(MockOptions::default());
    let line = cx
        .update(|app| {
            let a = &host(app).app;
            let b = a.buffer(&id)?;
            b.lines().iter().rev().find(|l| a.can_react(&id, l) && !l.is_self && l.reactions.is_empty()).map(|l| l.id)
        })
        .expect("the mock has a message to react to");
    cx.update_window(window, |_, w, app| chat.update(app, |c, cx| c.perform(UiAction::ReactMore(line), w, cx))).unwrap();
    advance(&mut cx, window, 100);
    assert_eq!(cx.update(|app| chat.read(app).reacting_to()), Some(line));
    cx.simulate_input(window, "tada");
    advance(&mut cx, window, 100);
    click_at(&mut cx, window, "emoji-0");
    assert_eq!(cx.update(|app| chat.read(app).reacting_to()), None, "the picker closed");
    advance(&mut cx, window, 500);
    let reacted = cx.update(|app| host(app).app.buffer(&id).and_then(|b| b.line_by_id(line)).map(|l| l.reactions.clone()));
    assert!(reacted.is_some_and(|r| r.iter().any(|(e, _)| e == "🎉")), "the search found :tada: and it was sent");
}
