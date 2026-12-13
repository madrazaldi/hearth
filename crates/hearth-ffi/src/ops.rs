//! Every call Swift makes: `{"op": "...", ...}` in, JSON out. Reads return
//! view data from `views`; the rest change the model the way the desktop's
//! `UiAction` handler (`hearth-app/src/ui/shell.rs`) does.

use crate::host::Host;
use crate::views::{self, byte_of, parse_level, Buf};
use base64::Engine as _;
use hearth_core::config::{normalize_fingerprint, ProxyKind};
use hearth_core::irc::transport::Fallback;
use hearth_model::composer::{ComposerKey, KeyOutcome};
use hearth_model::history::GapFrom;
use hearth_model::panels::{AliasForm, ChannelSort, HighlightsForm, NetworkDraft, ServerForm};
use hearth_model::search_panel::{PanelScope, SearchKey};
use hearth_model::state::AvatarState;
use hearth_model::state::PreviewState;
use hearth_model::types::{ServerConfig, Settings};
use hearth_model::{BufId, Line, Reply};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    // ── Reads ──
    Snapshot,
    Messages {
        limit: usize,
        #[serde(default)]
        filter: String,
        #[serde(default)]
        dark: bool,
    },
    Members {
        #[serde(default)]
        query: String,
        #[serde(default)]
        dark: bool,
    },
    Switcher,
    Search,
    Browser,
    Mentions,
    ChannelInfo {
        #[serde(default)]
        dark: bool,
    },
    NickMenu {
        nick: String,
    },
    MessageMenu {
        line: u64,
    },
    /// A picture as base64 bytes: an avatar or a preview's image, by URL.
    Image {
        url: String,
    },
    /// Emoji whose names match, for the picker.
    Emoji {
        query: String,
    },
    Aliases,
    Highlights {
        server: String,
    },
    HighlightTest {
        server: String,
        words: String,
        never: String,
        sample: String,
        sample_from: String,
    },
    TakeResult {
        req: u64,
    },

    // ── Lifecycle ──
    SetFocused {
        focused: bool,
    },
    /// Whether the open buffer is on screen (on iPhone the sidebar can cover it).
    SetChatVisible {
        visible: bool,
    },
    /// Back from the background: sockets rarely survive a suspension.
    Resume,
    /// Write debounced saves now: iOS may end a suspended app without warning.
    FlushSaves,
    NotificationTapped {
        tag: u64,
    },

    // ── Buffers ──
    OpenBuffer {
        id: Buf,
    },
    Step {
        delta: i32,
        #[serde(default)]
        unread_only: bool,
    },
    ToggleNetwork {
        conn: String,
    },
    CloseBuffer {
        id: Buf,
    },
    Rejoin {
        id: Buf,
    },
    MarkRead {
        id: Buf,
    },
    MarkUnread {
        id: Buf,
    },
    MarkNetworkRead {
        conn: String,
    },
    MarkAllRead,
    SetPinned {
        id: Buf,
        pinned: bool,
    },
    SetNotify {
        id: Buf,
        level: Option<String>,
    },
    Join {
        channel: String,
    },
    OpenQuery {
        nick: String,
    },
    OpenUrl {
        url: String,
    },
    Connect {
        server: String,
    },
    Disconnect {
        server: String,
    },
    Reconnect {
        server: String,
    },

    // ── Messages ──
    Viewport {
        at_bottom: bool,
        near_top: bool,
        #[serde(default)]
        filtering: bool,
    },
    Older,
    FillGap {
        after: i64,
        before: i64,
        /// Load from the gap's older edge forward (`true`), or from its newer edge back.
        from_after: bool,
    },
    Reply {
        line: u64,
    },
    CancelReply,
    JumpToReply {
        line: u64,
    },
    React {
        line: u64,
        emoji: String,
    },
    Delete {
        line: u64,
    },
    CopyLine {
        line: u64,
    },
    CopyText {
        text: String,
    },
    Quote {
        line: u64,
    },
    Mention {
        nick: String,
    },

    // ── Composer ──
    ComposerEdit {
        text: String,
        caret: usize,
    },
    /// The caret moved without an edit.
    ComposerCaret {
        caret: usize,
    },
    ComposerKey {
        key: String,
        #[serde(default)]
        shift: bool,
    },
    ComposerSubmit,
    ComposerPickEmoji {
        index: usize,
    },
    ComposerPickCommand {
        index: usize,
    },
    /// Put `text` over the selection (UTF-16 `start..end`), or append it without one.
    ComposerInsert {
        text: String,
        start: Option<usize>,
        end: Option<usize>,
    },
    ComposerWrap {
        start: usize,
        end: usize,
        code: String,
    },
    ComposerColor {
        start: usize,
        end: usize,
        color: u8,
    },
    Run {
        line: String,
    },
    Upload {
        name: String,
        mime: String,
        data: String,
        /// The buffer it was picked in: loading a photo can outlast a switch.
        buffer: Option<Buf>,
    },

    // ── Panels ──
    ToggleSwitcher,
    SwitcherQuery {
        query: String,
    },
    SwitcherChoose {
        index: usize,
    },
    SearchOpen,
    SearchClose,
    SearchQuery {
        query: String,
    },
    SearchScope {
        scope: String,
    },
    SearchMore,
    SearchChoose {
        index: usize,
    },
    SearchComplete {
        name: String,
    },
    SearchAddFilter {
        prefix: String,
    },
    SearchKey {
        key: String,
    },
    ToggleMentions,
    OpenMention {
        buf: Buf,
        time: i64,
        msgid: Option<String>,
    },
    ToggleChannelInfo,
    ToggleMembers,
    BrowseChannels {
        conn: Option<String>,
    },
    BrowserQuery {
        query: String,
    },
    BrowserSort {
        sort: String,
    },
    BrowserJoin {
        name: String,
    },
    BrowserRefresh,
    BrowserClose,
    Watch {
        nick: String,
        on: bool,
    },
    Ignore {
        mask: String,
        on: bool,
    },
    DismissToast {
        id: u64,
    },
    ToastAction {
        id: u64,
    },

    // ── Settings ──
    OpenSettings {
        tab: String,
        server: Option<String>,
    },
    CloseSettings,
    /// The server an `irc://` link to an unknown host left for the add-server form, once.
    TakeServerDraft,
    /// Merge these keys into the settings.
    UpdateSettings {
        patch: Value,
    },
    /// Validate the server form; `{ok: server}` or `{error}`.
    SubmitServer {
        server: Value,
        autojoin: String,
        perform: String,
        connect: bool,
    },
    DeleteServer {
        id: String,
    },
    GenerateCert {
        server: String,
    },
    CertInfo {
        path: String,
    },
    BouncerSave {
        conn: String,
        netid: Option<String>,
        name: String,
        host: String,
        port: String,
        tls: bool,
        nickname: String,
        username: String,
        pass: String,
    },
    BouncerDelete {
        conn: String,
        netid: String,
    },
    HighlightsSave {
        server: String,
        words: String,
        never: String,
    },
    AliasSave {
        name: String,
        body: String,
    },
    AliasRemove {
        name: String,
    },
    ClearLogs,
    Export {
        format: Option<String>,
    },

    // ── First run ──
    WelcomeChoose {
        preset: String,
    },
    /// Save and connect. `channels`, when given, is typed text that becomes the autojoin list.
    WelcomeConnect {
        server: Value,
        #[serde(default)]
        channels: Option<String>,
    },
    /// What is wrong with a nickname, for the first-run nick step.
    NickProblem {
        nick: String,
        max_len: usize,
        network: String,
    },
    /// The server form's transport or TLS switch: the port follows, as `ServerForm` moves it.
    ServerFormSwitch {
        server: Value,
        websocket: Option<bool>,
        tls: Option<bool>,
    },
    WelcomeEdit,
    WelcomeDone,
}

/// A line of the open buffer by id.
fn line(h: &Host, id: u64) -> Option<(BufId, Line)> {
    let buf = h.app.active()?.clone();
    let line = h.app.buffer(&buf)?.lines().iter().rev().find(|l| l.id == id)?.clone();
    Some((buf, line))
}

fn active(h: &Host) -> Option<BufId> {
    h.app.active().cloned()
}

/// What the desktop's server form checks itself (`hearth-app/src/ui/settings/server_form.rs`),
/// so the form can stay open with the problem instead of the save failing out of sight.
fn check_connection_options(c: &mut ServerConfig) -> Result<(), &'static str> {
    if c.proxy.kind != ProxyKind::None {
        c.proxy.host = c.proxy.host.trim().to_string();
        if c.proxy.host.is_empty() || c.proxy.port == 0 {
            return Err("The proxy needs a host and a port.");
        }
    }
    c.pinned_cert_sha256 = match c.pinned_cert_sha256.trim() {
        "" => String::new(),
        pin => normalize_fingerprint(pin).ok_or("The pinned certificate is a SHA-256 fingerprint: 64 hex digits.")?,
    };
    if !c.pinned_cert_sha256.is_empty() && !c.tls {
        return Err("A pinned certificate needs TLS.");
    }
    c.fallback_encoding = c.fallback_encoding.trim().to_string();
    if Fallback::for_label(&c.fallback_encoding).is_none() {
        return Err("Unknown fallback encoding. Try windows-1252, windows-1251, KOI8-R, ISO-8859-15, Shift_JIS or GBK.");
    }
    Ok(())
}

fn ok() -> Value {
    json!({ "ok": true })
}

fn to(v: impl serde::Serialize) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// Run one call. Errors come back as `{"error": "..."}`. Calls that can change the
/// composer's text also answer with it, so the text field follows at once.
pub fn call(h: &mut Host, op: Op) -> Value {
    let touches_composer = matches!(
        op,
        Op::ComposerEdit { .. }
            | Op::ComposerKey { .. }
            | Op::ComposerSubmit
            | Op::ComposerPickEmoji { .. }
            | Op::ComposerPickCommand { .. }
            | Op::ComposerInsert { .. }
            | Op::ComposerWrap { .. }
            | Op::ComposerColor { .. }
            | Op::Quote { .. }
            | Op::Mention { .. }
    );
    let mut v = run(h, op);
    if touches_composer {
        if let (Some(obj), Some(a)) = (v.as_object_mut(), active(h)) {
            let (draft, caret) = h.app.composer(&a).map(|c| (c.text.clone(), views::utf16_of(&c.text, c.caret))).unwrap_or_default();
            obj.insert("draft".into(), Value::String(draft));
            obj.insert("caret".into(), caret.into());
        }
    }
    v
}

fn run(h: &mut Host, op: Op) -> Value {
    let app = &mut h.app;
    match op {
        Op::Snapshot => to(views::snapshot(h)),
        Op::Messages { limit, filter, dark } => to(views::messages(h, limit.max(1), &filter, dark)),
        Op::Members { query, dark } => to(views::members(h, &query, dark)),
        Op::Switcher => to(views::switcher(app)),
        Op::Search => to(views::search(app)),
        Op::Browser => to(views::browser(app)),
        Op::Mentions => to(views::mentions(app)),
        Op::ChannelInfo { dark } => to(views::channel_info(app, dark)),
        Op::NickMenu { nick } => to(views::nick_menu(h, &nick)),
        Op::MessageMenu { line } => {
            let Some(id) = active(h) else { return Value::Null };
            match h.app.message_menu(&id, line) {
                Some(m) => json!({
                    "lineId": m.line_id, "sender": m.sender, "canReply": m.can_reply, "canReact": m.can_react,
                    "canDelete": m.can_delete, "canCopy": m.can_copy, "link": m.link, "senderIgnored": m.sender_ignored,
                }),
                None => Value::Null,
            }
        }
        Op::Image { url } => {
            let data: Option<String> = match app.avatar(&url) {
                AvatarState::Ready(d) => Some(d.to_string()),
                _ => match app.preview(&url) {
                    PreviewState::Ready(p) => p.image.clone(),
                    _ => None,
                },
            };
            match data.as_deref().and_then(decode_data_url) {
                Some((mime, bytes)) => json!({ "mime": mime, "data": base64::engine::general_purpose::STANDARD.encode(bytes) }),
                None => Value::Null,
            }
        }
        Op::Emoji { query } => {
            let found = hearth_model::emoji::search_emoji(query.trim().trim_matches(':'), 300);
            Value::Array(found.into_iter().map(|e| json!({ "name": e.name, "ch": e.ch })).collect())
        }
        Op::Aliases => to(app.aliases_sorted()),
        Op::Highlights { server } => {
            let f = HighlightsForm::for_server(app, &server);
            json!({ "words": f.words, "never": f.never })
        }
        Op::HighlightTest { server, words, never, sample, sample_from } => {
            let f = HighlightsForm { words, never, sample, sample_from };
            let nick = app.servers.iter().find(|s| s.id == server).map(|s| s.nick.clone()).unwrap_or_default();
            let test = app.highlight_test(&server, &nick, &f).map(|t| json!({ "hit": t.hit, "why": t.why }));
            json!({ "errors": f.errors(), "test": test })
        }
        Op::TakeResult { req } => match app.take_result(req) {
            None => json!({ "pending": true }),
            Some(Ok(Reply::Cert(c))) => json!({ "ok": to(c) }),
            Some(Ok(Reply::Text(t))) => json!({ "ok": t }),
            Some(Ok(Reply::Server(s))) => json!({ "ok": to(s) }),
            Some(Ok(_)) => json!({ "ok": true }),
            Some(Err(e)) => json!({ "error": e }),
        },

        Op::SetFocused { focused } => {
            app.set_focused(focused);
            ok()
        }
        Op::SetChatVisible { visible } => {
            h.chat_visible = visible;
            ok()
        }
        Op::FlushSaves => {
            app.flush_saves();
            ok()
        }
        Op::Resume => {
            app.env().emit(hearth_model::Effect::ReconnectAll);
            ok()
        }
        Op::NotificationTapped { tag } => {
            h.notification_tapped(tag);
            ok()
        }

        Op::OpenBuffer { id } => {
            app.open(&(&id).into());
            ok()
        }
        Op::Step { delta, unread_only } => {
            app.step(delta, unread_only);
            ok()
        }
        Op::ToggleNetwork { conn } => {
            app.toggle_collapsed(&conn);
            ok()
        }
        Op::CloseBuffer { id } => {
            app.close_buffer(&(&id).into());
            ok()
        }
        Op::Rejoin { id } => {
            let id: BufId = (&id).into();
            if let Some(name) = app.buffer(&id).map(|b| b.name.clone()) {
                app.join(&id.conn, &name, None);
            }
            ok()
        }
        Op::MarkRead { id } => {
            app.mark_read(&(&id).into());
            ok()
        }
        Op::MarkUnread { id } => {
            app.mark_unread(&(&id).into());
            ok()
        }
        Op::MarkNetworkRead { conn } => {
            app.mark_network_read(&conn);
            ok()
        }
        Op::MarkAllRead => {
            app.mark_all_read();
            ok()
        }
        Op::SetPinned { id, pinned } => {
            app.set_pinned(&(&id).into(), pinned);
            ok()
        }
        Op::SetNotify { id, level } => {
            app.set_notify(&(&id).into(), parse_level(level.as_deref()));
            ok()
        }
        Op::Join { channel } => {
            if let Some(a) = active(h) {
                h.app.join(&a.conn, &channel, None);
            }
            ok()
        }
        Op::OpenQuery { nick } => {
            if let Some(a) = active(h) {
                if let Some(id) = h.app.query(&a.conn, &nick) {
                    h.app.open(&id);
                }
            }
            ok()
        }
        Op::OpenUrl { url } => {
            // irc:// links open here, never in the OS.
            if hearth_model::irc_url::is_irc_url(&url) {
                app.open_irc_url(&url);
            } else {
                h.outbox.push(crate::host::OsEffect::OpenUrl { url });
            }
            ok()
        }
        Op::Connect { server } => {
            app.env().emit(hearth_model::Effect::Connect { server });
            ok()
        }
        Op::Disconnect { server } => {
            app.env().emit(hearth_model::Effect::Disconnect { server, reason: None });
            ok()
        }
        Op::Reconnect { server } => {
            // A bouncer network's connection reconnects through its server, as `/reconnect` does.
            let server = app.conn(&server).map_or(server, |c| c.server_id.clone());
            app.env().emit(hearth_model::Effect::Reconnect { server });
            ok()
        }

        Op::Viewport { at_bottom, near_top, filtering } => {
            // A late scroll callback from a list that is leaving the screen marks nothing read.
            if !h.chat_visible {
                return ok();
            }
            views::viewport(&mut h.app, at_bottom, near_top, filtering);
            ok()
        }
        Op::Older => {
            views::older(app);
            ok()
        }
        Op::FillGap { after, before, from_after } => {
            if let Some(id) = active(h) {
                let gap = hearth_model::buffer::Gap { after, before };
                h.app.fill_gap(&id, gap, if from_after { GapFrom::After } else { GapFrom::Before });
            }
            ok()
        }
        Op::Reply { line: l } => {
            if let Some((buf, line)) = line(h, l) {
                h.app.start_reply(&buf, &line);
            }
            ok()
        }
        Op::CancelReply => {
            if let Some(a) = active(h) {
                h.app.cancel_reply(&a);
            }
            ok()
        }
        Op::JumpToReply { line: l } => {
            if let Some((buf, line)) = line(h, l) {
                if let Some(msgid) = line.reply_to {
                    // An unloaded parent is older than the reply: history loads back from there.
                    let time = h.app.buffer(&buf).and_then(|b| b.find_msgid(&msgid)).map_or(line.time, |p| p.time);
                    h.app.jump_to(&buf, time, Some(&msgid));
                }
            }
            ok()
        }
        Op::React { line: l, emoji } => {
            if let Some((buf, line)) = line(h, l) {
                h.app.react(&buf, &line, &emoji);
            }
            ok()
        }
        Op::Delete { line: l } => {
            if let Some((buf, line)) = line(h, l) {
                h.app.redact(&buf, &line);
            }
            ok()
        }
        Op::CopyLine { line: l } => {
            if let Some((_, line)) = line(h, l) {
                h.app.copy_line(&line);
            }
            ok()
        }
        Op::CopyText { text } => {
            app.copy_text(&text);
            ok()
        }
        Op::Quote { line: l } => {
            if let Some((buf, line)) = line(h, l) {
                h.app.composer_quote(&buf, &line);
            }
            ok()
        }
        Op::Mention { nick } => {
            if let Some(a) = active(h) {
                h.app.composer_mention(&a, &format!("{nick}: "));
            }
            ok()
        }

        Op::ComposerEdit { text, caret } => {
            if let Some(a) = active(h) {
                let caret = byte_of(&text, caret);
                h.app.composer_edit(&a, &text, caret);
            }
            ok()
        }
        Op::ComposerCaret { caret } => {
            if let Some(a) = active(h) {
                let draft = h.app.composer(&a).map(|c| c.text.clone()).unwrap_or_default();
                h.app.composer_set_caret(&a, byte_of(&draft, caret));
            }
            ok()
        }
        Op::ComposerKey { key, shift } => {
            let key = match key.as_str() {
                "up" => ComposerKey::Up,
                "down" => ComposerKey::Down,
                "tab" => ComposerKey::Tab,
                "enter" => ComposerKey::Enter,
                "escape" => ComposerKey::Escape,
                _ => return json!({ "error": "unknown key" }),
            };
            let Some(a) = active(h) else { return json!({ "outcome": "ignored" }) };
            let outcome = match h.app.composer_key(&a, key, shift) {
                KeyOutcome::Ignored => "ignored",
                KeyOutcome::Handled => "handled",
                KeyOutcome::Sent => "sent",
                KeyOutcome::Blur => "blur",
            };
            json!({ "outcome": outcome })
        }
        Op::ComposerSubmit => {
            let sent = active(h).is_some_and(|a| h.app.composer_submit(&a));
            json!({ "sent": sent })
        }
        Op::ComposerPickEmoji { index } => {
            if let Some(a) = active(h) {
                h.app.composer_pick_emoji(&a, index);
            }
            ok()
        }
        Op::ComposerPickCommand { index } => {
            if let Some(a) = active(h) {
                h.app.composer_pick_command(&a, index);
            }
            ok()
        }
        Op::ComposerInsert { text, start, end } => {
            if let Some(a) = active(h) {
                match (start, end) {
                    (Some(start), Some(end)) => {
                        let draft = h.app.composer(&a).map(|c| c.text.clone()).unwrap_or_default();
                        h.app.composer_insert_at(&a, byte_of(&draft, start), byte_of(&draft, end), &text);
                    }
                    _ => h.app.composer_insert(&a, &text),
                }
            }
            ok()
        }
        Op::ComposerWrap { start, end, code } => {
            if let (Some(a), Some(code)) = (active(h), code.chars().next()) {
                let text = h.app.composer(&a).map(|c| c.text.clone()).unwrap_or_default();
                h.app.composer_wrap(&a, byte_of(&text, start), byte_of(&text, end), code);
            }
            ok()
        }
        Op::ComposerColor { start, end, color } => {
            if let Some(a) = active(h) {
                let text = h.app.composer(&a).map(|c| c.text.clone()).unwrap_or_default();
                h.app.composer_color(&a, byte_of(&text, start), byte_of(&text, end), color);
            }
            ok()
        }
        Op::Run { line } => {
            if let Some(a) = active(h) {
                h.app.run_input(&a, &line, None);
            }
            ok()
        }
        Op::Upload { name, mime, data, buffer } => {
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) else { return json!({ "error": "bad data" }) };
            if let Some(a) = buffer.as_ref().map(BufId::from).or_else(|| active(h)) {
                h.app.upload_bytes(&a, &name, &mime, bytes);
            }
            ok()
        }

        Op::ToggleSwitcher => {
            app.toggle_switcher();
            ok()
        }
        Op::SwitcherQuery { query } => {
            app.switcher_set_query(&query);
            ok()
        }
        Op::SwitcherChoose { index } => {
            app.switcher_choose(Some(index));
            ok()
        }
        Op::SearchOpen => {
            app.search_open();
            ok()
        }
        Op::SearchClose => {
            app.search_close();
            ok()
        }
        Op::SearchQuery { query } => {
            app.search_set_query(&query);
            ok()
        }
        Op::SearchScope { scope } => {
            app.search_set_scope(match scope.as_str() {
                "network" => PanelScope::Network,
                "buffer" => PanelScope::Buffer,
                _ => PanelScope::All,
            });
            ok()
        }
        Op::SearchMore => {
            app.search_more();
            ok()
        }
        Op::SearchChoose { index } => {
            app.search_choose(index);
            ok()
        }
        Op::SearchComplete { name } => {
            app.search_complete(&name);
            ok()
        }
        Op::SearchAddFilter { prefix } => {
            app.search_add_filter(&prefix);
            ok()
        }
        Op::SearchKey { key } => {
            let key = match key.as_str() {
                "down" => SearchKey::Down,
                "up" => SearchKey::Up,
                "tab" => SearchKey::Tab,
                _ => SearchKey::Enter,
            };
            json!({ "handled": app.search_key(key) })
        }
        Op::ToggleMentions => {
            app.toggle_mentions();
            ok()
        }
        Op::OpenMention { buf, time, msgid } => {
            app.mentions_open = false;
            app.jump_to(&(&buf).into(), time, msgid.as_deref());
            ok()
        }
        Op::ToggleChannelInfo => {
            app.toggle_channel_info();
            ok()
        }
        Op::ToggleMembers => {
            app.toggle_members();
            ok()
        }
        Op::BrowseChannels { conn } => {
            let conn = conn.or_else(|| active(h).map(|a| a.conn));
            if let Some(c) = conn {
                h.app.browse_channels(&c);
            }
            ok()
        }
        Op::BrowserQuery { query } => {
            app.browser_set_query(&query);
            ok()
        }
        Op::BrowserSort { sort } => {
            app.browser_set_sort(match sort.as_str() {
                "name" => ChannelSort::Name,
                "topic" => ChannelSort::Topic,
                _ => ChannelSort::Users,
            });
            ok()
        }
        Op::BrowserJoin { name } => {
            app.browser_join(&name);
            ok()
        }
        Op::BrowserRefresh => {
            if let Some(c) = app.browser_conn.clone() {
                app.refresh_channel_list(&c);
            }
            ok()
        }
        Op::BrowserClose => {
            app.close_channel_browser();
            ok()
        }
        Op::Watch { nick, on } => {
            if let Some(a) = active(h) {
                if on {
                    h.app.watch(&a.conn, &nick);
                } else {
                    h.app.unwatch(&a.conn, &nick);
                }
            }
            ok()
        }
        Op::Ignore { mask, on } => {
            if on {
                app.ignore(&mask);
            } else {
                app.unignore(&mask);
            }
            ok()
        }
        Op::DismissToast { id } => {
            app.dismiss_toast(id);
            ok()
        }
        Op::ToastAction { id } => {
            app.run_toast_action(id);
            ok()
        }

        Op::OpenSettings { tab, server } => {
            app.open_settings(&tab, server.as_deref());
            ok()
        }
        Op::TakeServerDraft => json!({ "server": app.server_draft.take() }),
        Op::CloseSettings => {
            app.close_settings();
            ok()
        }
        Op::UpdateSettings { patch } => {
            let mut v = app.settings.to_value();
            if let (Some(obj), Some(p)) = (v.as_object_mut(), patch.as_object()) {
                for (k, val) in p {
                    obj.insert(k.clone(), val.clone());
                }
            }
            let next = Settings::from_value(&v);
            app.update_settings(|s| *s = next);
            ok()
        }
        Op::SubmitServer { server, autojoin, perform, connect } => {
            let server: ServerConfig = match serde_json::from_value(server) {
                Ok(s) => s,
                Err(e) => return json!({ "error": e.to_string() }),
            };
            let mut form = ServerForm::new(server);
            form.autojoin = autojoin;
            form.perform = perform;
            match form.submit() {
                Ok(mut s) => {
                    if let Err(e) = check_connection_options(&mut s) {
                        return json!({ "error": e });
                    }
                    let req = app.save_server(s, connect);
                    json!({ "ok": true, "req": req })
                }
                Err(e) => json!({ "error": e }),
            }
        }
        Op::DeleteServer { id } => {
            app.delete_server(&id);
            ok()
        }
        Op::GenerateCert { server } => json!({ "req": app.request_generate_cert(&server) }),
        Op::CertInfo { path } => json!({ "req": app.request_cert_info(&path) }),
        Op::BouncerSave { conn, netid, name, host, port, tls, nickname, username, pass } => {
            let d = NetworkDraft { netid, name, host, port, tls, nickname, username, pass };
            json!({ "ok": app.bouncer_save(&conn, &d) })
        }
        Op::BouncerDelete { conn, netid } => {
            app.bouncer_delete(&conn, &netid);
            ok()
        }
        Op::HighlightsSave { server, words, never } => {
            let f = HighlightsForm { words, never, ..Default::default() };
            let errors = f.errors();
            if errors.is_empty() {
                app.highlights_save(&server, &f);
            }
            json!({ "errors": errors })
        }
        Op::AliasSave { name, body } => {
            let mut f = AliasForm { name, body, tried: false };
            let saved = app.alias_save(&mut f);
            json!({ "ok": saved, "error": if saved { None } else { f.error() }, "shadows": f.shadows_builtin() })
        }
        Op::AliasRemove { name } => {
            app.alias_remove(&name);
            ok()
        }
        Op::ClearLogs => {
            app.clear_logs();
            ok()
        }
        Op::Export { format } => {
            if let Some(a) = active(h) {
                let cmd = match format.as_deref() {
                    Some("json") => "/export json",
                    _ => "/export text",
                };
                h.app.run_input(&a, cmd, None);
            }
            ok()
        }

        Op::WelcomeChoose { preset } => {
            app.welcome_choose(&preset);
            ok()
        }
        Op::WelcomeConnect { server, channels } => match serde_json::from_value::<ServerConfig>(server) {
            Ok(mut s) => {
                if let Some(text) = channels {
                    s.autojoin = hearth_model::onboarding::parse_channels(&text);
                }
                app.welcome_connect(Some(s));
                ok()
            }
            Err(e) => json!({ "error": e.to_string() }),
        },
        Op::NickProblem { nick, max_len, network } => json!({ "problem": hearth_model::onboarding::nick_error(nick.trim(), max_len, &network) }),
        Op::ServerFormSwitch { server, websocket, tls } => match serde_json::from_value::<ServerConfig>(server) {
            Ok(s) => {
                let mut form = ServerForm::new(s);
                if let Some(ws) = websocket {
                    form.set_transport(ws);
                }
                if let Some(tls) = tls {
                    form.set_tls(tls);
                }
                to(form.server)
            }
            Err(e) => json!({ "error": e.to_string() }),
        },
        Op::WelcomeEdit => {
            app.welcome_edit_after_failure();
            ok()
        }
        Op::WelcomeDone => {
            app.welcome_done();
            ok()
        }
    }
}

/// `data:<mime>;base64,<bytes>` to its parts.
fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()).ok()?;
    Some((mime.to_string(), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_data_urls() {
        assert_eq!(decode_data_url("data:image/png;base64,aGk="), Some(("image/png".into(), b"hi".to_vec())));
        assert_eq!(decode_data_url("https://example.com/a.png"), None);
    }
}
