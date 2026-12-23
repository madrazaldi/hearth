//! What the iOS views read, as JSON: the model's state laid out the way
//! `hearth-app/src/ui/bind.rs` lays it out for the desktop views. Nothing here
//! changes the model except asking for pictures that are missing.
//!
//! Pictures (avatars, previews) are never inlined in a snapshot: a view gets
//! their URL once they are ready and reads the bytes once with the `image` op.

use crate::host::Host;
use hearth_model::composer::Suggestions;
use hearth_model::format::{irc_palette, parse_formatting, strip_formatting, Color, Span};
use hearth_model::history::HistMode;
use hearth_model::media::{fit_box, media_label};
use hearth_model::nickcolor::nick_color;
use hearth_model::panels::{presence, MemberRow, SwitcherItem};
use hearth_model::rows::{block_of, event_glyph, event_parts, row_kind, summarize_run, EventPart, RowKind};
use hearth_model::state::{AvatarState, PreviewState, ToastActionKind, ToastKind};
use hearth_model::time::format_full;
use hearth_model::timeline::Item;
use hearth_model::types::{ConnStatus, Line, NotifyLevel};
use hearth_model::welcome::WelcomeFlow;
use hearth_model::{App, BufId, BufferKind, Conn};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A buffer's identity across the boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Buf {
    pub conn: String,
    pub key: String,
}

impl From<&BufId> for Buf {
    fn from(b: &BufId) -> Buf {
        Buf { conn: b.conn.clone(), key: b.key.clone() }
    }
}

impl From<&Buf> for BufId {
    fn from(b: &Buf) -> BufId {
        BufId::new(b.conn.clone(), b.key.clone())
    }
}

fn kind_str(k: BufferKind) -> &'static str {
    match k {
        BufferKind::Server => "server",
        BufferKind::Channel => "channel",
        BufferKind::Query => "query",
    }
}

fn state_str(s: ConnStatus) -> &'static str {
    match s {
        ConnStatus::Connected => "connected",
        ConnStatus::Disconnected => "disconnected",
        _ => "connecting",
    }
}

fn level_str(l: Option<NotifyLevel>) -> Option<&'static str> {
    l.map(|l| match l {
        NotifyLevel::All => "all",
        NotifyLevel::Mentions => "mentions",
        NotifyLevel::None => "none",
    })
}

pub fn parse_level(s: Option<&str>) -> Option<NotifyLevel> {
    match s? {
        "all" => Some(NotifyLevel::All),
        "mentions" => Some(NotifyLevel::Mentions),
        "none" => Some(NotifyLevel::None),
        _ => None,
    }
}

/// UTF-16 offset of a byte offset (Swift strings index by UTF-16 in NSRange).
pub fn utf16_of(s: &str, byte: usize) -> usize {
    let mut b = byte.min(s.len());
    while !s.is_char_boundary(b) {
        b -= 1;
    }
    s[..b].encode_utf16().count()
}

/// Byte offset of a UTF-16 offset, snapped to a character boundary.
pub fn byte_of(s: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (i, ch) in s.char_indices() {
        if units >= utf16 {
            return i;
        }
        units += ch.len_utf16();
    }
    s.len()
}

/// Pictures the views wanted that have not been asked for yet.
#[derive(Default)]
pub struct Asks {
    avatars: Vec<String>,
    previews: Vec<String>,
}

impl Asks {
    pub fn flush(self, app: &mut App) {
        for u in self.avatars {
            app.request_avatar(&u);
        }
        for u in self.previews {
            app.request_preview(&u);
        }
    }
}

/// The avatar's URL once its picture is ready (read the bytes with the `image` op).
fn avatar(app: &App, url: Option<String>, asks: &mut Asks) -> Option<String> {
    let url = url.filter(|_| app.settings.load_avatars)?;
    match app.avatar(&url) {
        AvatarState::Ready(_) => Some(url),
        AvatarState::NotLoaded => {
            asks.avatars.push(url);
            None
        }
        _ => None,
    }
}

// ── Snapshot ────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub rev: u64,
    pub mock: bool,
    pub ready: bool,
    pub welcoming: bool,
    pub welcome: Option<WelcomeView>,
    pub networks: Vec<NetworkView>,
    pub footer: Option<FooterView>,
    pub active: Option<Buf>,
    pub header: Option<HeaderView>,
    pub notice: Option<NoticeView>,
    pub composer: Option<ComposerView>,
    pub toasts: Vec<ToastView>,
    pub settings: Value,
    pub servers: Vec<ServerRow>,
    pub settings_open: Option<SettingsOpen>,
    pub switcher_open: bool,
    pub search_open: bool,
    pub mentions_open: bool,
    pub channel_info_open: bool,
    pub browser_open: bool,
    pub can_search: bool,
    pub attention: u32,
    pub title: String,
    pub outbox: Vec<crate::host::OsEffect>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsOpen {
    pub tab: String,
    pub server_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkView {
    pub id: String,
    pub name: String,
    pub state: &'static str,
    pub status_label: String,
    pub is_control: bool,
    pub collapsed: bool,
    pub hidden_highlights: usize,
    pub away: bool,
    pub unread: usize,
    pub highlights: usize,
    pub server_buffer: Buf,
    pub buffers: Vec<BufferRow>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BufferRow {
    pub id: Buf,
    pub kind: &'static str,
    pub name: String,
    pub unread: usize,
    pub highlights: usize,
    pub level: Option<&'static str>,
    pub joined: bool,
    pub online: Option<bool>,
    pub typing: bool,
    pub avatar: Option<String>,
    pub pinned: bool,
    pub draft: bool,
    pub label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FooterView {
    pub conn: String,
    pub nick: String,
    pub status_text: String,
    pub state: &'static str,
    pub away: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderView {
    pub id: Buf,
    pub kind: &'static str,
    pub title: String,
    pub topic: Option<String>,
    pub topic_spans: Vec<SpanView>,
    pub topic_note: Option<String>,
    pub subtitle: Option<String>,
    pub joined: bool,
    pub level: Option<&'static str>,
    pub online: Option<bool>,
    pub member_count: usize,
    pub show_members: bool,
    pub avatar: Option<String>,
    pub pinned: bool,
    pub can_react: bool,
    pub can_monitor: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeView {
    pub text: String,
    pub busy: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerView {
    pub buffer: Buf,
    pub nick: String,
    pub placeholder: String,
    pub reply_to: Option<ReplyRef>,
    pub draft: String,
    /// UTF-16 offset.
    pub caret: usize,
    pub typing: Vec<String>,
    pub suggestions: SuggestionsView,
    pub can_upload: bool,
    pub uploading: u32,
    pub split_into: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyRef {
    pub nick: String,
    pub text: String,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SuggestionsView {
    None,
    Commands { items: Vec<CommandView>, index: usize },
    Emoji { query: String, items: Vec<EmojiView>, index: usize },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandView {
    pub name: String,
    pub usage: String,
    pub help: String,
    pub alias: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmojiView {
    pub name: String,
    pub ch: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToastView {
    pub id: u64,
    pub text: String,
    pub error: bool,
    pub action: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRow {
    pub config: Value,
    pub status: Option<&'static str>,
    pub conn: Option<String>,
    pub is_bouncer: bool,
    pub networks: Vec<BouncerNetwork>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BouncerNetwork {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: String,
    pub tls: bool,
    pub nickname: String,
    pub username: String,
    pub state: &'static str,
    pub error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WelcomeView {
    pub presets: Vec<PresetView>,
    pub preset: Option<String>,
    pub step: String,
    /// The steps for the chosen network, in order.
    pub flow: Vec<String>,
    pub server: Value,
    pub saving: bool,
    pub failure: Option<String>,
    pub friendly: Option<Friendly>,
    pub stages: Vec<StageView>,
    pub stage: usize,
    pub status: &'static str,
    pub nick_note: Option<String>,
    pub sasl_failed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetView {
    pub id: String,
    pub label: String,
    pub blurb: String,
    pub kind: &'static str,
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub nick_len: usize,
    pub sasl: Option<bool>,
    pub account_note: Option<String>,
    pub channels: Vec<String>,
}

#[derive(Serialize)]
pub struct Friendly {
    pub title: String,
    pub hint: String,
}

#[derive(Serialize)]
pub struct StageView {
    pub key: String,
    pub label: String,
}

fn welcome(app: &App) -> WelcomeView {
    use hearth_model::onboarding::PresetKind;
    let w = &app.welcome;
    let presets = WelcomeFlow::presets()
        .into_iter()
        .map(|p| PresetView {
            id: p.id.into(),
            label: p.label.into(),
            blurb: p.blurb.into(),
            kind: match p.kind {
                PresetKind::Network => "network",
                PresetKind::Bouncer => "bouncer",
                PresetKind::Custom => "custom",
            },
            host: p.host.into(),
            port: p.port,
            tls: p.tls,
            nick_len: p.nick_len.unwrap_or(30),
            sasl: p.sasl,
            account_note: p.account_note.map(String::from),
            channels: p.channels.iter().map(|c| c.to_string()).collect(),
        })
        .collect();
    let (stages, stage) = app.welcome_stages();
    WelcomeView {
        presets,
        preset: w.preset.as_ref().map(|p| p.id.to_string()),
        step: format!("{:?}", w.step).to_lowercase(),
        flow: w.flow().iter().map(|s| format!("{s:?}").to_lowercase()).collect(),
        server: serde_json::to_value(&w.server).unwrap_or(Value::Null),
        saving: w.saving,
        failure: w.failure.as_ref().map(|f| f.raw.clone()),
        friendly: app.welcome_friendly().map(|f| Friendly { title: f.title, hint: f.hint }),
        stages: stages.into_iter().map(|s| StageView { key: s.key.into(), label: s.label }).collect(),
        stage,
        status: app.welcome_status(),
        nick_note: app.welcome_nick_note(),
        sasl_failed: app.welcome_sasl_failed(),
    }
}

pub fn snapshot(h: &mut Host) -> Snapshot {
    let mut asks = Asks::default();
    let snap = build_snapshot(h, &mut asks);
    asks.flush(&mut h.app);
    snap
}

fn build_snapshot(h: &mut Host, asks: &mut Asks) -> Snapshot {
    let outbox = std::mem::take(&mut h.outbox);
    let mock = h.is_mock();
    let app = &h.app;
    Snapshot {
        rev: app.revision(),
        mock,
        ready: app.ready,
        welcoming: app.welcoming(),
        welcome: app.welcoming().then(|| welcome(app)),
        networks: sidebar(app, asks),
        footer: footer(app),
        active: app.active().map(Buf::from),
        header: header(app, asks),
        notice: notice(app),
        composer: composer(app),
        toasts: app
            .toasts
            .iter()
            .map(|t| ToastView {
                id: t.id,
                text: t.text.clone(),
                error: t.kind == ToastKind::Error,
                action: t.action.as_ref().map(|a| match &a.kind {
                    ToastActionKind::SaveLogin { .. } => a.label.clone(),
                }),
            })
            .collect(),
        settings: app.settings.to_value(),
        servers: servers(app),
        settings_open: app.settings_open.as_ref().map(|s| SettingsOpen { tab: s.tab.clone(), server_id: s.server_id.clone() }),
        switcher_open: app.switcher.is_some(),
        search_open: app.search_panel.open,
        mentions_open: app.mentions_open,
        channel_info_open: app.channel_info_open,
        browser_open: app.browser_conn.is_some(),
        can_search: app.can_search(),
        attention: app.attention(),
        title: app.window_title(),
        outbox,
    }
}

fn sidebar(app: &App, asks: &mut Asks) -> Vec<NetworkView> {
    let mut networks: Vec<NetworkView> = Vec::new();
    for n in app.sidebar() {
        let Some(buf) = n.buf.clone() else {
            networks.push(NetworkView {
                id: n.conn.clone(),
                name: n.name,
                state: state_str(n.status),
                status_label: n.status_label,
                is_control: n.is_control,
                collapsed: n.collapsed,
                hidden_highlights: n.hidden_highlights,
                away: n.away,
                unread: n.unread,
                highlights: n.highlights,
                server_buffer: Buf::from(&BufId::server(&n.conn)),
                buffers: Vec::new(),
            });
            continue;
        };
        let Some(group) = networks.last_mut() else { continue };
        let avatar = match (n.kind, app.conn(&n.conn)) {
            (BufferKind::Query, Some(c)) => avatar(app, c.profile(&n.name).avatar, asks),
            _ => None,
        };
        group.buffers.push(BufferRow {
            id: Buf::from(&buf),
            kind: kind_str(n.kind),
            name: n.name,
            unread: n.unread,
            highlights: n.highlights,
            level: level_str(n.level),
            joined: n.joined,
            online: n.online,
            typing: n.typing,
            avatar,
            pinned: n.pinned,
            draft: n.draft,
            label: n.label,
        });
    }
    networks
}

fn footer(app: &App) -> Option<FooterView> {
    // The open network's account, else the first real one.
    let c = app.active_conn().filter(|c| !c.is_control()).or_else(|| app.conns().find(|c| !c.is_control()))?;
    Some(FooterView {
        conn: c.id.clone(),
        nick: if c.nick.is_empty() { "\u{2014}".into() } else { c.nick.clone() },
        status_text: format!("{} \u{b7} {}", presence(c), c.name()),
        state: state_str(c.status),
        away: c.away,
    })
}

fn header(app: &App, asks: &mut Asks) -> Option<HeaderView> {
    let b = app.active_buffer()?;
    let c = app.conn(&b.conn_id)?;
    let id = b.id();
    let subtitle = match b.kind {
        BufferKind::Server if c.is_control() => {
            let n = c.networks.len();
            Some(format!("Bouncer \u{b7} {n} network{}", if n == 1 { "" } else { "s" }))
        }
        BufferKind::Server if c.netid.is_some() => {
            let attrs = c.parent_id.as_ref().and_then(|p| app.conn(p)).zip(c.netid.as_ref()).and_then(|(p, n)| p.networks.get(n));
            Some(match attrs.and_then(|a| a.get("host").filter(|h| !h.is_empty())) {
                Some(host) => match attrs.and_then(|a| a.get("port")).filter(|p| !p.is_empty()) {
                    Some(port) => format!("{host}:{port} via bouncer"),
                    None => format!("{host} via bouncer"),
                },
                None => "via bouncer".into(),
            })
        }
        BufferKind::Server => {
            app.servers.iter().find(|s| s.id == c.server_id).map(|s| format!("{}:{}{}", s.host, s.port, if s.tls { " \u{b7} TLS" } else { "" }))
        }
        BufferKind::Query => b.member(&b.name).and_then(|m| m.user.as_ref().map(|u| format!("{u}@{}", m.host.clone().unwrap_or_default()))),
        BufferKind::Channel => None,
    };
    let topic = (b.kind == BufferKind::Channel && !b.topic.is_empty()).then(|| b.topic.clone());
    let topic_note = topic.as_ref().filter(|_| !b.topic_by.is_empty()).map(|_| {
        let when = if b.topic_time > 0 { format!(" \u{b7} {}", format_full(b.topic_time, app.zone)) } else { String::new() };
        format!("Set by {}{when}", b.topic_by)
    });
    Some(HeaderView {
        topic_spans: topic.as_deref().map(|t| spans(t, true)).unwrap_or_default(),
        id: Buf::from(&id),
        kind: kind_str(b.kind),
        title: if b.kind == BufferKind::Server { c.name().to_string() } else { b.name.clone() },
        topic,
        topic_note,
        subtitle: subtitle.filter(|s| !s.is_empty()),
        joined: b.is_in(),
        level: level_str(app.notify_level(b)),
        online: (b.kind == BufferKind::Query).then(|| c.online.get(&c.fold(&b.name)).copied()).flatten(),
        member_count: b.member_count(),
        show_members: app.settings.show_members,
        avatar: if b.kind == BufferKind::Query { avatar(app, c.profile(&b.name).avatar, asks) } else { None },
        pinned: app.is_pinned(b),
        can_react: b.kind != BufferKind::Server && c.can_tag("draft/react"),
        can_monitor: c.can_monitor(),
    })
}

fn notice(app: &App) -> Option<NoticeView> {
    let b = app.active_buffer()?;
    if b.kind == BufferKind::Server {
        return None;
    }
    let c = app.conn(&b.conn_id)?;
    match c.status {
        ConnStatus::Connected => None,
        ConnStatus::Disconnected => {
            Some(NoticeView { text: format!("Disconnected{}.", c.error.as_ref().map(|e| format!(" \u{2014} {e}")).unwrap_or_default()), busy: false })
        }
        _ => Some(NoticeView { text: format!("Connecting to {}\u{2026}", c.name()), busy: true }),
    }
}

fn composer(app: &App) -> Option<ComposerView> {
    let b = app.active_buffer()?;
    let c = app.conn(&b.conn_id)?;
    let id = b.id();
    let text = &b.composer.text;
    let suggestions = match app.composer_suggestions(&id) {
        Suggestions::None => SuggestionsView::None,
        Suggestions::Commands { items, index } => SuggestionsView::Commands {
            items: items.into_iter().map(|c| CommandView { name: c.name, usage: c.usage, help: c.help, alias: c.alias }).collect(),
            index,
        },
        Suggestions::Emoji { query, items, index, .. } => {
            SuggestionsView::Emoji { query, items: items.into_iter().map(|e| EmojiView { name: e.name.into(), ch: e.ch.into() }).collect(), index }
        }
    };
    Some(ComposerView {
        nick: c.nick.clone(),
        placeholder: app.composer_placeholder(&id),
        reply_to: b.reply_to.as_ref().map(|l| ReplyRef { nick: l.nick.clone(), text: strip_formatting(&l.text) }),
        draft: text.clone(),
        caret: utf16_of(text, b.composer.caret),
        typing: b.typing.keys().cloned().collect(),
        suggestions,
        can_upload: app.can_upload(&id),
        uploading: b.composer.uploading,
        split_into: app.composer_split_count(&id),
        buffer: Buf::from(&id),
    })
}

fn servers(app: &App) -> Vec<ServerRow> {
    app.servers
        .iter()
        .map(|s| {
            let conn = app.conns().find(|c| c.server_id == s.id && c.parent_id.is_none());
            let is_bouncer = conn.is_some_and(|c| c.is_control());
            let networks = match conn.filter(|_| is_bouncer) {
                Some(c) => app
                    .bouncer_networks(&c.id)
                    .into_iter()
                    .map(|(id, attrs)| {
                        let get = |k: &str| attrs.get(k).cloned().unwrap_or_default();
                        let child = app.conns().find(|k| k.parent_id.as_deref() == Some(c.id.as_str()) && k.netid.as_deref() == Some(id.as_str()));
                        BouncerNetwork {
                            name: attrs.get("name").cloned().unwrap_or_else(|| id.clone()),
                            host: get("host"),
                            port: get("port"),
                            tls: attrs.get("tls").map(String::as_str) != Some("0"),
                            nickname: get("nickname"),
                            username: get("username"),
                            state: child.map_or("disconnected", |k| state_str(k.status)),
                            error: child.and_then(|k| k.error.clone()),
                            id,
                        }
                    })
                    .collect(),
                None => Vec::new(),
            };
            ServerRow {
                config: serde_json::to_value(s).unwrap_or(Value::Null),
                status: conn.map(|c| state_str(c.status)),
                conn: conn.map(|c| c.id.clone()),
                is_bouncer,
                networks,
            }
        })
        .collect()
}

// ── Formatted text ──────────────────────────────────────────

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpanView {
    pub text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub underline: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub strike: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mono: bool,
    /// 0xRRGGBB, or -1 for the theme's text colour and -2 for its background.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fg: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bg: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

fn color(c: Color, dark: bool) -> i64 {
    match c {
        Color::Palette(n) => irc_palette(dark)[(n as usize) % 16] as i64,
        Color::Rgb(v) => v as i64,
        Color::Foreground => -1,
        Color::Background => -2,
    }
}

pub fn spans(text: &str, dark: bool) -> Vec<SpanView> {
    parse_formatting(text).into_iter().map(|s: Span| span_view(s, dark)).collect()
}

fn span_view(s: Span, dark: bool) -> SpanView {
    SpanView {
        text: s.text,
        bold: s.bold,
        italic: s.italic,
        underline: s.underline,
        strike: s.strike,
        mono: s.mono,
        fg: s.fg.map(|c| color(c, dark)),
        bg: s.bg.map(|c| color(c, dark)),
        href: s.href,
        channel: s.channel,
    }
}

// ── Messages ────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagesView {
    pub buffer: Buf,
    pub lines_rev: u64,
    pub me: String,
    pub channel: bool,
    pub layout: String,
    /// Items before the first one sent.
    pub skipped: usize,
    pub rows: Vec<RowView>,
    /// The row to scroll to after a jump.
    pub focus: Option<String>,
    pub flash: Option<u64>,
    pub unread: usize,
    pub filtered: bool,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RowView {
    Day {
        key: String,
        label: String,
    },
    Unread {
        key: String,
    },
    Line {
        key: String,
        cont: bool,
        line: Box<LineView>,
    },
    Run {
        key: String,
        summary: String,
        clock: String,
        lines: Vec<LineView>,
    },
    #[serde(rename_all = "camelCase")]
    Gap {
        key: String,
        after: i64,
        before: i64,
        can_fill: bool,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineView {
    pub id: u64,
    pub time: i64,
    pub kind: String,
    pub row: &'static str,
    pub nick: String,
    pub nick_color: Option<u32>,
    pub spans: Vec<SpanView>,
    pub is_self: bool,
    pub highlight: bool,
    pub redacted: bool,
    pub prefix: Option<String>,
    pub reactions: Vec<ReactionView>,
    pub reply: Option<ReplyRef>,
    pub clock: String,
    pub full_time: String,
    pub display_name: Option<String>,
    pub avatar: Option<String>,
    pub preview: Option<PreviewView>,
    pub nsfw: bool,
    pub glyph: String,
    pub event: Vec<EventPartView>,
    pub whois: Option<WhoisView>,
    pub block: Option<BlockView>,
    pub can_reply: bool,
    pub can_react: bool,
    pub can_delete: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactionView {
    pub emoji: String,
    pub nicks: Vec<String>,
    pub mine: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewView {
    pub url: String,
    pub ready: bool,
    pub kind: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub site: Option<String>,
    pub has_image: bool,
    pub width: f32,
    pub height: f32,
    pub animated: bool,
    pub media_label: String,
}

#[derive(Serialize)]
#[serde(tag = "type", content = "text", rename_all = "camelCase")]
pub enum EventPartView {
    Nick(String),
    Text(String),
    Faint(String),
    Mono(String),
    Quote(Vec<SpanView>),
    Rich(Vec<SpanView>),
    JoinButton(String),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhoisView {
    pub nick: String,
    pub user_host: String,
    pub rows: Vec<WhoisRowView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhoisRowView {
    pub label: String,
    pub value: String,
    pub mono: bool,
    pub spans: Option<Vec<SpanView>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockView {
    pub title: String,
    pub spans: Vec<SpanView>,
}

fn line_view(app: &App, id: &BufId, me: &str, l: &Line, dark: bool, asks: &mut Asks) -> LineView {
    let info = app.row_info(id, l);
    let kind = row_kind(l);
    let preview = info.preview_url.clone().and_then(|url| match app.preview(&url) {
        PreviewState::NotLoaded => {
            asks.previews.push(url.clone());
            Some(PreviewView::loading(url))
        }
        PreviewState::Loading => Some(PreviewView::loading(url)),
        PreviewState::Unavailable => None,
        PreviewState::Ready(p) => {
            // Image links show only when inline images are on; pages always get their card.
            if p.kind == "image" && !app.settings.inline_images {
                return None;
            }
            let size = match (p.width, p.height) {
                (Some(w), Some(h)) if p.image.is_some() => {
                    let b = fit_box(w, h);
                    (b.width as f32, b.height as f32)
                }
                _ => (0.0, 0.0),
            };
            Some(PreviewView {
                url,
                ready: true,
                kind: p.kind.clone(),
                title: p.title.clone(),
                description: p.description.clone(),
                site: p.site.clone(),
                has_image: p.image.is_some(),
                width: size.0,
                height: size.1,
                animated: p.animated,
                media_label: media_label(&p),
            })
        }
    });
    let mine = |nicks: &[String]| nicks.iter().any(|n| n.eq_ignore_ascii_case(me));
    LineView {
        id: l.id,
        time: l.time,
        kind: serde_json::to_value(l.kind).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default(),
        row: match kind {
            RowKind::Talk => "talk",
            RowKind::Event => "event",
            RowKind::Whois => "whois",
            RowKind::Block => "block",
        },
        nick: l.nick.clone(),
        nick_color: (app.settings.nick_colors && !l.nick.is_empty()).then(|| nick_color(&l.nick, dark)),
        spans: if kind == RowKind::Talk { spans(&l.text, dark) } else { Vec::new() },
        is_self: l.is_self,
        highlight: l.highlight,
        redacted: l.redacted,
        prefix: l.prefix.clone(),
        reactions: l.reactions.iter().map(|(e, n)| ReactionView { emoji: e.clone(), mine: mine(n), nicks: n.clone() }).collect(),
        reply: info.reply_to.map(|(nick, text)| ReplyRef { nick, text }),
        clock: info.clock,
        full_time: info.full_time,
        display_name: info.display_name,
        avatar: avatar(app, info.avatar, asks),
        preview,
        nsfw: info.nsfw,
        glyph: event_glyph(l.kind).into(),
        event: if kind == RowKind::Event {
            event_parts(l)
                .into_iter()
                .map(|p| match p {
                    EventPart::Nick(s) => EventPartView::Nick(s),
                    EventPart::Text(s) => EventPartView::Text(s),
                    EventPart::Faint(s) => EventPartView::Faint(s),
                    EventPart::Mono(s) => EventPartView::Mono(s),
                    EventPart::Quote(s) => EventPartView::Quote(spans(&s, dark)),
                    EventPart::Rich(s) => EventPartView::Rich(spans(&s, dark)),
                    EventPart::JoinButton(s) => EventPartView::JoinButton(s),
                })
                .collect()
        } else {
            Vec::new()
        },
        whois: app.whois_card(l).map(|w| WhoisView {
            nick: w.nick,
            user_host: w.user_host,
            rows: w
                .rows
                .into_iter()
                .map(|r| WhoisRowView { label: r.label.into(), spans: r.rich.then(|| spans(&r.value, dark)), value: r.value, mono: r.mono })
                .collect(),
        }),
        block: block_of(l).map(|(title, text)| BlockView { title, spans: spans(&text, dark) }),
        can_reply: app.can_reply(id, l),
        can_react: app.can_react(id, l) && !l.redacted,
        can_delete: app.can_redact(id, l) && !l.redacted,
    }
}

impl PreviewView {
    fn loading(url: String) -> PreviewView {
        PreviewView {
            url,
            ready: false,
            kind: String::new(),
            title: None,
            description: None,
            site: None,
            has_image: false,
            width: 0.0,
            height: 0.0,
            animated: false,
            media_label: String::new(),
        }
    }
}

/// The newest `limit` rows of the open buffer (more when a jump lands further back).
pub fn messages(h: &mut Host, limit: usize, filter: &str, dark: bool) -> Option<MessagesView> {
    let visible = h.chat_visible;
    let app = &mut h.app;
    let id = app.active()?.clone();
    // The newest lines are on screen and the app is in front: they count as read, whether they
    // arrived just now, the buffer was just opened or the app came back (as the desktop's sync does).
    let switched = h.shown.as_ref() != Some(&id);
    h.shown = Some(id.clone());
    if filter.trim().is_empty() {
        if switched {
            app.at_bottom = true;
        }
        if app.focused && visible && app.at_bottom {
            app.mark_seen(&id);
        }
    }
    // A jump asks for a row: take it, and make sure the window reaches it.
    let focus = app.take_focus(&id, filter);
    let mut asks = Asks::default();
    let view = {
        let app = &h.app;
        let b = app.buffer(&id)?;
        let c = app.conn(&id.conn)?;
        let tl = app.timeline(&id, filter)?;
        let lines = b.lines();
        let n = tl.items.len();
        let mut start = n.saturating_sub(limit);
        if let Some(f) = &focus {
            start = start.min(f.item.saturating_sub(20));
        }
        let rows = tl.items[start..]
            .iter()
            .map(|it| match it {
                Item::Day { key, label, .. } => RowView::Day { key: key.clone(), label: label.clone() },
                Item::Unread { key, .. } => RowView::Unread { key: key.clone() },
                Item::Line { key, line, cont, .. } => {
                    RowView::Line { key: key.clone(), cont: *cont, line: Box::new(line_view(app, &id, &c.nick, &lines[*line], dark, &mut asks)) }
                }
                Item::Run { key, lines: idx, time } => {
                    let refs: Vec<&Line> = idx.iter().map(|i| &lines[*i]).collect();
                    RowView::Run {
                        key: key.clone(),
                        summary: summarize_run(&refs),
                        clock: app.clock(*time),
                        lines: refs.iter().map(|l| line_view(app, &id, &c.nick, l, dark, &mut asks)).collect(),
                    }
                }
                Item::Gap { key, gap, .. } => RowView::Gap { key: key.clone(), after: gap.after, before: gap.before, can_fill: app.can_fill_gap(&id) },
            })
            .collect();
        MessagesView {
            buffer: Buf::from(&id),
            lines_rev: b.lines_rev(),
            me: c.nick.clone(),
            channel: b.kind == BufferKind::Channel,
            layout: serde_json::to_value(app.settings.layout).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default(),
            skipped: start,
            rows,
            focus: focus.and_then(|f| tl.items.get(f.item).map(|i| i.key().to_string())),
            flash: app.flash_line(),
            unread: app.summary(&id).unread,
            filtered: !filter.trim().is_empty(),
        }
    };
    asks.flush(&mut h.app);
    Some(view)
}

/// The scroll position changed: mark read at the bottom, load older history near the top.
pub fn viewport(app: &mut App, at_bottom: bool, near_top: bool, filtering: bool) {
    if let Some(id) = app.active().cloned() {
        app.viewport_changed(&id, at_bottom, near_top, filtering);
    }
}

/// Load older history for the open buffer.
pub fn older(app: &mut App) {
    if let Some(id) = app.active().cloned() {
        app.fetch_history(&id, HistMode::Before);
    }
}

// ── Side panels ─────────────────────────────────────────────

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum MemberRowView {
    Head {
        title: String,
        count: usize,
    },
    #[serde(rename_all = "camelCase")]
    Member {
        nick: String,
        prefix: String,
        away: bool,
        account: Option<String>,
        realname: Option<String>,
        display_name: Option<String>,
        color: Option<u32>,
        avatar: Option<String>,
        label: String,
    },
}

pub fn members(h: &mut Host, query: &str, dark: bool) -> Vec<MemberRowView> {
    let mut asks = Asks::default();
    let out = {
        let app = &h.app;
        let Some(id) = app.active().cloned() else { return Vec::new() };
        let Some(c) = app.conn(&id.conn) else { return Vec::new() };
        app.member_rows(&id, query)
            .into_iter()
            .map(|r| match r {
                MemberRow::Head { title, count } => MemberRowView::Head { title, count },
                MemberRow::Member { member: m, label, .. } => {
                    let p = c.profile(&m.nick);
                    MemberRowView::Member {
                        color: app.settings.nick_colors.then(|| nick_color(&m.nick, dark)),
                        avatar: avatar(app, p.avatar, &mut asks),
                        display_name: p.display_name,
                        nick: m.nick,
                        prefix: m.prefix,
                        away: m.away,
                        account: m.account,
                        realname: m.realname.filter(|r| !r.is_empty()),
                        label,
                    }
                }
            })
            .collect()
    };
    asks.flush(&mut h.app);
    out
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitcherRow {
    pub id: Option<Buf>,
    pub join: Option<String>,
    pub label: String,
    pub place: String,
    pub kind: &'static str,
    pub unread: usize,
    pub highlights: usize,
    pub muted: bool,
}

pub fn switcher(app: &App) -> Vec<SwitcherRow> {
    app.switcher_results()
        .into_iter()
        .map(|i| match i {
            SwitcherItem::Buffer { id, label, place, kind, unread, highlights, muted, .. } => {
                SwitcherRow { id: Some(Buf::from(&id)), join: None, label, place, kind: kind_str(kind), unread, highlights, muted }
            }
            SwitcherItem::Join { channel } => SwitcherRow {
                id: None,
                label: format!("Join {channel}"),
                join: Some(channel),
                place: String::new(),
                kind: "channel",
                unread: 0,
                highlights: 0,
                muted: false,
            },
        })
        .collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NickMenuView {
    pub nick: String,
    pub display_name: Option<String>,
    pub user_host: Option<String>,
    pub prefix: String,
    pub online: Option<bool>,
    pub away: bool,
    pub ignored: bool,
    pub account: Option<String>,
    pub realname: Option<String>,
    pub is_self: bool,
    pub can_monitor: bool,
    pub watched: bool,
    pub can_moderate: bool,
    pub is_op: bool,
    pub is_voice: bool,
    pub ban_mask: String,
    pub avatar: Option<String>,
}

pub fn nick_menu(h: &mut Host, nick: &str) -> Option<NickMenuView> {
    let mut asks = Asks::default();
    let view = {
        let app = &h.app;
        let id = app.active()?.clone();
        let m = app.nick_menu(&id, nick)?;
        let member = m.member.as_ref();
        NickMenuView {
            avatar: avatar(app, m.avatar.clone(), &mut asks),
            nick: m.nick.clone(),
            display_name: m.display_name.clone(),
            user_host: member.and_then(|x| x.user.as_ref().map(|u| format!("{u}@{}", x.host.clone().unwrap_or_default()))),
            prefix: member.map(|x| x.prefix.clone()).unwrap_or_default(),
            online: m.online,
            away: member.is_some_and(|x| x.away),
            ignored: m.ignored,
            account: member.and_then(|x| x.account.clone()),
            realname: member.and_then(|x| x.realname.clone()).filter(|r| !r.is_empty()),
            is_self: m.is_self,
            can_monitor: m.can_watch,
            watched: m.watched,
            can_moderate: m.can_moderate,
            is_op: m.is_op,
            is_voice: m.is_voice,
            ban_mask: m.ban_mask,
        }
    };
    asks.flush(&mut h.app);
    Some(view)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelInfoView {
    pub name: String,
    pub topic: String,
    pub topic_spans: Vec<SpanView>,
    pub topic_note: Option<String>,
    pub modes: String,
    pub mode_notes: Vec<String>,
    pub members: usize,
    pub bans: Vec<BanView>,
    pub can_moderate: bool,
    pub url: Option<String>,
}

#[derive(Serialize)]
pub struct BanView {
    pub mask: String,
    pub note: String,
}

pub fn channel_info(app: &App, dark: bool) -> Option<ChannelInfoView> {
    let d = app.channel_details(app.active()?)?;
    Some(ChannelInfoView {
        topic_spans: spans(&d.topic, dark),
        name: d.name,
        topic: d.topic,
        topic_note: d.topic_note,
        modes: d.modes,
        mode_notes: d.mode_notes,
        members: d.members,
        bans: d.bans.into_iter().map(|b| BanView { mask: b.mask, note: b.note }).collect(),
        can_moderate: d.can_moderate,
        url: d.url,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionView {
    pub buf: Buf,
    pub place: String,
    pub nick: String,
    pub text: String,
    pub time: i64,
    pub when: String,
    pub msgid: Option<String>,
    pub unread: bool,
}

pub fn mentions(app: &App) -> Vec<MentionView> {
    app.mentions()
        .into_iter()
        .map(|m| MentionView {
            buf: Buf::from(&m.buf),
            place: m.place,
            nick: m.nick,
            text: m.text,
            time: m.time,
            when: m.when,
            msgid: m.msgid,
            unread: m.unread,
        })
        .collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserViewJson {
    pub network: String,
    pub query: String,
    pub sort: &'static str,
    pub sort_labels: Vec<(String, String)>,
    pub loading: bool,
    pub has_list: bool,
    pub total: usize,
    pub items: Vec<ChannelRow>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRow {
    pub name: String,
    pub users: u32,
    pub topic: String,
    pub joined: bool,
}

pub fn browser(app: &App) -> Option<BrowserViewJson> {
    use hearth_model::panels::ChannelSort;
    let conn_id = app.browser_conn.clone()?;
    let conn: &Conn = app.conn(&conn_id)?;
    let v = app.browser_view()?;
    let sort = |s: ChannelSort| match s {
        ChannelSort::Users => "users",
        ChannelSort::Name => "name",
        ChannelSort::Topic => "topic",
    };
    Some(BrowserViewJson {
        network: conn.name().to_string(),
        query: app.browser.query.clone(),
        sort: sort(app.browser.sort),
        sort_labels: [ChannelSort::Users, ChannelSort::Name, ChannelSort::Topic]
            .into_iter()
            .map(|s| (sort(s).to_string(), app.browser.sort_label(s).to_string()))
            .collect(),
        loading: v.loading,
        has_list: v.has_list,
        total: v.total,
        items: v
            .items
            .iter()
            .map(|c| ChannelRow {
                joined: conn.buffer(&c.name).is_some_and(|b| b.joined),
                name: c.name.clone(),
                users: c.users,
                topic: strip_formatting(&c.topic),
            })
            .collect(),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchView {
    pub query: String,
    pub scope: &'static str,
    pub origin: Option<(String, String)>,
    pub busy: bool,
    pub more: bool,
    pub has_more: bool,
    pub resumed: bool,
    pub hits: Vec<HitView>,
    pub suggestions: Vec<String>,
    pub filters: Vec<FilterView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HitView {
    pub buffer: String,
    pub network: String,
    pub nick: String,
    pub parts: Vec<(String, bool)>,
    pub stamp: String,
    pub reachable: bool,
}

#[derive(Serialize)]
pub struct FilterView {
    pub prefix: String,
    pub hint: String,
    pub label: String,
}

pub fn search(app: &App) -> SearchView {
    use hearth_model::search_panel::{PanelScope, FILTERS};
    let p = app.search_panel();
    SearchView {
        query: p.q.clone(),
        scope: match p.scope {
            PanelScope::All => "all",
            PanelScope::Network => "network",
            PanelScope::Buffer => "buffer",
        },
        origin: app.search_origin_name(),
        busy: p.busy,
        more: p.more,
        has_more: p.next.is_some(),
        resumed: p.resumed,
        hits: p
            .hits
            .iter()
            .map(|h| {
                let v = app.search_hit_view(h);
                HitView { buffer: v.buffer, network: v.network, nick: v.nick, parts: v.parts, stamp: v.stamp, reachable: v.reachable }
            })
            .collect(),
        suggestions: app.search_suggestions(),
        filters: FILTERS.iter().map(|f| FilterView { prefix: f.prefix.into(), hint: f.hint.into(), label: f.label.into() }).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_carets_between_bytes_and_utf16() {
        let s = "h\u{e9}\u{1f600}x";
        // h (1 byte, 1 unit), é (2 bytes, 1 unit), 😀 (4 bytes, 2 units), x.
        assert_eq!(utf16_of(s, 0), 0);
        assert_eq!(utf16_of(s, 3), 2);
        assert_eq!(utf16_of(s, 7), 4);
        assert_eq!(utf16_of(s, 2), 1, "a byte inside a character snaps back to its start");
        assert_eq!(byte_of(s, 4), 7);
        assert_eq!(byte_of(s, 3), 7, "half a surrogate pair snaps forward");
        assert_eq!(byte_of(s, 99), s.len());
    }

    #[test]
    fn names_variant_fields_in_camel_case() {
        // `rename_all` on a tagged enum renames only the tags; Swift reads `canFill`.
        let gap = serde_json::to_value(RowView::Gap { key: "g".into(), after: 1, before: 2, can_fill: true }).unwrap();
        assert_eq!(gap["type"], "gap");
        assert_eq!(gap["canFill"], true);
    }
}
