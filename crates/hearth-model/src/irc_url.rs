//! `irc://` and `ircs://` links: from the OS (a click in a browser, a second
//! launch) or from a message. Known servers are joined directly; an unknown one
//! opens the add-server form filled in, so a link alone never makes us connect
//! somewhere new.

use crate::buffer::BufferKind;
use crate::state::App;
use crate::types::{ConnStatus, ServerConfig};
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrcUrl {
    pub host: String,
    /// `None` when the link gives no port.
    pub port: Option<u16>,
    pub tls: bool,
    /// A channel (with its sigil) or, with `,isnick`, a nick.
    pub target: Option<String>,
    pub is_nick: bool,
    pub key: Option<String>,
}

impl IrcUrl {
    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or(if self.tls { 6697 } else { 6667 })
    }
}

/// Whether `s` is an `irc:` or `ircs:` link, which Hearth handles itself.
pub fn is_irc_url(s: &str) -> bool {
    let scheme = s.split(':').next().unwrap_or("").to_ascii_lowercase();
    scheme == "irc" || scheme == "ircs"
}

/// Parses `irc[s]://host[:port]/[target][,isnick|,needkey][?key=…]`. The
/// target may be written `#chan`, `%23chan`, or bare (`chan` means `#chan`).
pub fn parse(raw: &str) -> Option<IrcUrl> {
    let url = Url::parse(raw.trim()).ok()?;
    let tls = match url.scheme() {
        "irc" => false,
        "ircs" => true,
        _ => return None,
    };
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    // `irc://host/#chan` puts the channel in the fragment.
    let path = url.path().trim_start_matches('/');
    let raw_target = if path.is_empty() { url.fragment().map(|f| format!("#{f}")).unwrap_or_default() } else { path.to_string() };
    let raw_target = percent_decode(&raw_target)?;
    let mut parts = raw_target.split(',');
    let name = parts.next().unwrap_or("").trim();
    let flags: Vec<&str> = parts.map(str::trim).collect();
    let is_nick = flags.iter().any(|f| f.eq_ignore_ascii_case("isnick"));
    let target = (!name.is_empty() && !name.contains([' ', '\r', '\n', '\0'])).then(|| {
        if is_nick || name.starts_with(['#', '&', '+', '!']) {
            name.to_string()
        } else {
            format!("#{name}")
        }
    });
    let key = url.query_pairs().find(|(k, _)| k == "key").map(|(_, v)| v.into_owned()).filter(|k| !k.is_empty() && !k.contains([' ', '\r', '\n']));
    let is_nick = is_nick && target.is_some();
    Some(IrcUrl { host, port: url.port(), tls, target, is_nick, key })
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl App {
    /// The saved server a link points at: same host, and same port when it names one.
    pub fn server_for_url(&self, url: &IrcUrl) -> Option<&ServerConfig> {
        // An ircs: link never settles for a plaintext connection.
        let matches = |s: &&ServerConfig| s.host.eq_ignore_ascii_case(&url.host) && url.port.is_none_or(|p| p == s.port) && (s.tls || !url.tls);
        // Prefer the server that also agrees on TLS, then any on that host.
        self.servers.iter().filter(matches).max_by_key(|s| s.tls == url.tls)
    }

    /// Opens an `irc:`/`ircs:` link. Returns false if it is not one.
    pub fn open_irc_url(&mut self, raw: &str) -> bool {
        let Some(url) = parse(raw) else { return false };
        let Some(server) = self.server_for_url(&url).cloned() else {
            self.server_draft = Some(self.draft_for(&url));
            self.open_settings("servers", Some("new"));
            return true;
        };
        // The network's own connection, not one of a bouncer's children.
        let conn_id = self.conns.values().find(|c| c.server_id == server.id && c.netid.is_none()).map(|c| (c.id.clone(), c.status));
        let Some((conn_id, status)) = conn_id else {
            // Its connection does not exist until the engine adds it; the link waits for that.
            self.pending_urls.push((server.id.clone(), url));
            self.env.emit(crate::effect::Effect::Connect { server: server.id.clone() });
            return true;
        };
        self.open_url_on(&conn_id, status, &url);
        if status == ConnStatus::Disconnected {
            self.env.emit(crate::effect::Effect::Connect { server: server.id });
        }
        self.env.touch();
        true
    }

    /// Links that were waiting for this server's connection.
    pub(crate) fn open_pending_urls(&mut self, server: &str, conn_id: &str) {
        let (ready, rest) = std::mem::take(&mut self.pending_urls).into_iter().partition::<Vec<_>, _>(|(s, _)| s == server);
        self.pending_urls = rest;
        let Some(status) = self.conns.get(conn_id).map(|c| c.status) else { return };
        for (_, url) in ready {
            self.open_url_on(conn_id, status, &url);
        }
    }

    fn open_url_on(&mut self, conn_id: &str, status: ConnStatus, url: &IrcUrl) {
        let connected = status == ConnStatus::Connected;
        let key = url.key.clone();
        self.with_conn(conn_id, |app, conn| {
            match &url.target {
                Some(nick) if url.is_nick => {
                    app.query_in(conn, nick);
                }
                Some(chan) if connected => app.join_in(conn, chan, key.as_deref()),
                // Joined once registered, with the rest of the channels we mean to be in.
                Some(chan) => {
                    let k = conn.ensure(chan, Some(BufferKind::Channel));
                    let b = conn.buf_mut(&k).unwrap();
                    b.want_joined = true;
                    b.join_key = key.clone().unwrap_or_default();
                    app.open_in(conn, &k);
                }
                None => app.open_in(conn, ""),
            }
        });
    }

    /// A new server for the link, with the nick and name from the first saved server.
    fn draft_for(&self, url: &IrcUrl) -> ServerConfig {
        let base = self.servers.first();
        ServerConfig {
            name: url.host.clone(),
            host: url.host.clone(),
            port: url.port_or_default(),
            tls: url.tls,
            nick: base.map(|s| s.nick.clone()).unwrap_or_default(),
            realname: base.map(|s| s.realname.clone()).unwrap_or_default(),
            autojoin: url.target.iter().filter(|_| !url.is_nick).cloned().collect(),
            ..ServerConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(host: &str, port: Option<u16>, tls: bool, target: Option<&str>) -> IrcUrl {
        IrcUrl { host: host.into(), port, tls, target: target.map(String::from), is_nick: false, key: None }
    }

    #[test]
    fn parses_the_common_forms() {
        assert_eq!(parse("irc://irc.libera.chat/rust"), Some(u("irc.libera.chat", None, false, Some("#rust"))));
        assert_eq!(parse("ircs://irc.libera.chat:6697/%23rust"), Some(u("irc.libera.chat", Some(6697), true, Some("#rust"))));
        assert_eq!(parse("ircs://Irc.Example.org/#hearth"), Some(u("irc.example.org", None, true, Some("#hearth"))));
        assert_eq!(parse("irc://irc.example.org/&local"), Some(u("irc.example.org", None, false, Some("&local"))));
        assert_eq!(parse("irc://irc.example.org"), Some(u("irc.example.org", None, false, None)));
        assert_eq!(parse("IRCS://irc.example.org/"), Some(u("irc.example.org", None, true, None)));
        assert_eq!(parse("irc://irc.example.org/#"), Some(u("irc.example.org", None, false, Some("#"))));
    }

    #[test]
    fn reads_nicks_keys_and_ignores_unknown_flags() {
        let nick = parse("irc://irc.example.org/ann,isnick").unwrap();
        assert_eq!((nick.target.as_deref(), nick.is_nick), (Some("ann"), true));
        let keyed = parse("irc://irc.example.org/secret,needkey?key=hunter2").unwrap();
        assert_eq!((keyed.target.as_deref(), keyed.key.as_deref(), keyed.is_nick), (Some("#secret"), Some("hunter2"), false));
    }

    #[test]
    fn refuses_other_schemes_and_broken_targets() {
        for bad in ["https://example.com/rust", "irc:", "irc://", "ircs:///rust", "not a url", "irc://h/%ZZ"] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        // A target that would smuggle a second command is dropped, not sent.
        assert_eq!(parse("irc://h/a%0D%0AQUIT").unwrap().target, None);
        assert!(is_irc_url("IRCS://x") && is_irc_url("irc://x") && !is_irc_url("https://x"));
    }

    #[test]
    fn default_ports_follow_tls() {
        assert_eq!(u("h", None, true, None).port_or_default(), 6697);
        assert_eq!(u("h", None, false, None).port_or_default(), 6667);
        assert_eq!(u("h", Some(7000), false, None).port_or_default(), 7000);
    }
}

#[cfg(test)]
mod app_tests {
    use crate::testing::*;
    use crate::types::ServerConfig;
    use crate::{App, Effect};

    fn app_with_server() -> App {
        let mut app = new_app();
        app.servers.push(ServerConfig { id: CONN.into(), host: "irc.example.org".into(), port: 6697, tls: true, nick: "me".into(), ..Default::default() });
        connect(&mut app, &[], &[]);
        sent(&mut app);
        app
    }

    #[test]
    fn a_link_to_a_known_server_joins_the_channel_there() {
        let mut app = app_with_server();
        assert!(app.open_irc_url("ircs://irc.example.org/rust"));
        assert_eq!(sent(&mut app), vec!["JOIN #rust"]);
        assert!(app.server_draft.is_none());
    }

    #[test]
    fn a_link_to_a_joined_channel_just_opens_it() {
        let mut app = app_with_server();
        feed(&mut app, &[":me!u@h JOIN #rust"]);
        app.open(&crate::BufId::server(CONN));
        sent(&mut app);
        assert!(app.open_irc_url("irc://IRC.example.org/%23rust"));
        assert!(sent(&mut app).is_empty());
        assert_eq!(app.active_key().as_deref(), Some("c||#rust"));
    }

    #[test]
    fn a_nick_link_opens_a_conversation() {
        let mut app = app_with_server();
        assert!(app.open_irc_url("irc://irc.example.org/ann,isnick"));
        assert_eq!(app.active_key().as_deref(), Some("c||ann"));
    }

    #[test]
    fn a_link_while_disconnected_reconnects_and_joins_after_registering() {
        let mut app = app_with_server();
        app.handle_events(&[crate::types::IrcEvent::Status { conn: CONN.into(), status: crate::types::ConnStatus::Disconnected, error: None, retry_in: None }]);
        effects(&mut app);
        assert!(app.open_irc_url("irc://irc.example.org/rust"));
        let effects = effects(&mut app);
        assert!(effects.iter().any(|e| matches!(e, Effect::Connect { server } if server == CONN)), "{effects:?}");
        assert!(buf(&app, "#rust").want_joined);
        assert_eq!(app.active_key().as_deref(), Some("c||#rust"));
    }

    #[test]
    fn a_link_to_a_server_not_connected_yet_joins_once_its_connection_exists() {
        let mut app = new_app();
        app.servers.push(ServerConfig { id: CONN.into(), host: "irc.example.org".into(), port: 6697, tls: true, nick: "me".into(), ..Default::default() });
        assert!(app.open_irc_url("ircs://irc.example.org/rust"));
        assert!(effects(&mut app).iter().any(|e| matches!(e, Effect::Connect { server } if server == CONN)));
        app.handle_events(&[crate::types::IrcEvent::ConnAdded { conn: CONN.into(), server: CONN.into(), parent: None, netid: None }]);
        assert!(buf(&app, "#rust").want_joined);
    }

    #[test]
    fn an_ircs_link_does_not_use_a_plaintext_server() {
        let mut app = new_app();
        app.servers.push(ServerConfig { id: CONN.into(), host: "irc.example.org".into(), port: 6667, tls: false, nick: "me".into(), ..Default::default() });
        assert!(app.open_irc_url("ircs://irc.example.org/rust"));
        assert!(app.server_draft.as_ref().is_some_and(|d| d.tls), "set up a TLS server instead");
    }

    #[test]
    fn an_unknown_server_opens_a_filled_in_form_instead_of_connecting() {
        let mut app = app_with_server();
        assert!(app.open_irc_url("irc://irc.other.net:6667/chat"));
        let draft = app.server_draft.clone().expect("a draft");
        assert_eq!((draft.host.as_str(), draft.port, draft.tls, draft.nick.as_str()), ("irc.other.net", 6667, false, "me"));
        assert_eq!(draft.autojoin, vec!["#chat"]);
        assert_eq!(app.settings_open.as_ref().map(|s| (s.tab.as_str(), s.server_id.as_deref())), Some(("servers", Some("new"))));
        assert!(!effects(&mut app).iter().any(|e| matches!(e, Effect::Connect { .. } | Effect::SaveServer { .. })));
        assert!(!app.open_irc_url("https://irc.other.net/chat"));
    }
}
