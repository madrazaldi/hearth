//! Uploads to a soju.im/FILEHOST endpoint, authenticated with the same
//! credentials as the IRC session.

use crate::config::ServerConfig;
use crate::preview::{check_public, PublicResolver};
use anyhow::{anyhow, Context, Result};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the endpoint may go without answering; a large file takes as long as it takes to send.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Nothing larger is sent. File hosts refuse far less; this stops a mistaken drop of a disk image.
pub const MAX_UPLOAD: u64 = 512 * 1024 * 1024;

/// What to upload.
pub enum Payload {
    Bytes(Vec<u8>),
    /// Read from disk as it is sent, so its size does not matter to memory.
    File {
        file: tokio::fs::File,
        len: u64,
    },
}

impl From<Vec<u8>> for Payload {
    fn from(bytes: Vec<u8>) -> Self {
        Payload::Bytes(bytes)
    }
}

impl Payload {
    /// Open the file at `path` for upload, unless it is too large or not a file.
    pub async fn open(path: &Path) -> Result<Payload> {
        Self::open_within(path, MAX_UPLOAD).await
    }

    async fn open_within(path: &Path, limit: u64) -> Result<Payload> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        let file = tokio::fs::File::open(path).await.with_context(|| format!("could not open {name}"))?;
        let meta = file.metadata().await.with_context(|| format!("could not read {name}"))?;
        if !meta.is_file() {
            return Err(anyhow!("{name} is not a file"));
        }
        within(&name, meta.len(), limit)?;
        Ok(Payload::File { file, len: meta.len() })
    }

    fn len(&self) -> u64 {
        match self {
            Payload::Bytes(b) => b.len() as u64,
            Payload::File { len, .. } => *len,
        }
    }
}

fn within(name: &str, len: u64, limit: u64) -> Result<()> {
    let mb = |n: u64| n.div_ceil(1024 * 1024);
    if len > limit {
        return Err(anyhow!("{name} is too large to upload ({} MB; the limit is {} MB)", mb(len), mb(limit)));
    }
    Ok(())
}

/// Whether the upload endpoint is on the machine the IRC connection goes to. Only for a host
/// no one else's DNS can answer for (an address, or a LAN-only name): a public name could be
/// re-pointed at the user's network between the IRC connection and the upload.
fn is_irc_host(endpoint: &reqwest::Url, server: &ServerConfig) -> bool {
    let tidy = |h: &str| h.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    let irc = tidy(&server.host);
    // Not a single-label name: a DNS search suffix could turn it into a name in someone else's zone.
    let local_name = irc.parse::<std::net::IpAddr>().is_ok() || [".local", ".lan", ".home.arpa", ".internal"].iter().any(|t| irc.ends_with(t));
    !irc.is_empty() && local_name && endpoint.host_str().is_some_and(|h| tidy(h) == irc)
}

pub async fn upload(server: &ServerConfig, url: &str, filename: &str, content_type: &str, body: impl Into<Payload>) -> Result<String> {
    let body = body.into();
    within(filename, body.len(), MAX_UPLOAD)?;
    let (user, pass) = if !server.sasl_password.is_empty() {
        let user = if server.sasl_username.is_empty() { &server.nick } else { &server.sasl_username };
        (user.clone(), server.sasl_password.clone())
    } else {
        (server.username.clone(), server.password.clone())
    };
    // The endpoint comes from the server (ISUPPORT), so it is checked before it gets the credentials.
    let endpoint = reqwest::Url::parse(url).context("the server's upload address is not a URL")?;
    match endpoint.scheme() {
        "https" => {}
        "http" if pass.is_empty() || !server.tls => {}
        "http" => return Err(anyhow!("the server's upload address is not encrypted, so your password was not sent to it")),
        other => return Err(anyhow!("the server's upload address uses {other}, which is not supported")),
    }
    // The upload would leave from this machine's own address, which is what the proxy hides.
    if !server.proxy.is_none() {
        return Err(anyhow!("uploads do not go through this server's proxy yet, so nothing was sent"));
    }
    let mut client = reqwest::Client::builder()
        // A proxy from the environment would resolve the address itself, past the check below.
        .no_proxy()
        .danger_accept_invalid_certs(server.accept_invalid_certs)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(IDLE_TIMEOUT);
    // A server must not be able to aim the file and the password at something on the user's
    // network. Its own machine is the exception: a bouncer on a LAN serves its uploads there.
    if !is_irc_host(&endpoint, server) {
        check_public(&endpoint, false).await.map_err(|e| {
            if e.to_string().starts_with("could not resolve") {
                e.context("upload failed")
            } else {
                anyhow!("the server's upload address is on a private or local network and is not the server itself, so nothing was sent to it")
            }
        })?;
        client = client.dns_resolver(Arc::new(PublicResolver { loopback: false }));
    }
    let safe_name: String = filename.chars().filter(|c| !c.is_control() && *c != '"').collect();
    let mut req = client
        .build()?
        .post(endpoint.clone())
        .header("Content-Type", if content_type.is_empty() { "application/octet-stream" } else { content_type })
        .header("Content-Disposition", format!("attachment; filename=\"{safe_name}\""));
    req = match body {
        Payload::Bytes(bytes) => req.body(bytes),
        // A stream has no length of its own; say it, or the body goes out chunked.
        Payload::File { file, len } => req.header(reqwest::header::CONTENT_LENGTH, len).body(reqwest::Body::from(file)),
    };
    if !pass.is_empty() {
        req = req.basic_auth(user, Some(pass));
    }
    let resp = req.send().await.context("upload failed")?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("upload rejected ({status}): {}", text.trim()));
    }
    let location = resp.headers().get("Location").and_then(|v| v.to_str().ok()).ok_or_else(|| anyhow!("server did not return a file URL"))?;
    Ok(endpoint.join(location)?.to_string())
}

pub fn guess_type(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" | "log" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Seen {
        method: String,
        headers: Vec<(String, Vec<u8>)>,
        body: Vec<u8>,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&[u8]> {
            self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_slice())
        }

        fn text(&self, name: &str) -> Option<String> {
            self.header(name).map(|v| String::from_utf8_lossy(v).into_owned())
        }
    }

    type Log = Arc<Mutex<Vec<Seen>>>;

    /// An HTTP server on loopback that answers every request with `response`.
    async fn host(response: impl Into<String>) -> (String, Log) {
        let response: Arc<str> = Arc::from(response.into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/files/up", listener.local_addr().unwrap());
        let seen: Log = Arc::default();
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let (log, response) = (log.clone(), response.clone());
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = raw[..head_end].to_vec();
                    let mut lines = head.split(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l));
                    let method = String::from_utf8_lossy(lines.next().unwrap()).split(' ').next().unwrap().to_string();
                    let headers: Vec<(String, Vec<u8>)> = lines
                        .filter_map(|l| {
                            let i = l.iter().position(|&b| b == b':')?;
                            Some((String::from_utf8_lossy(&l[..i]).into_owned(), l[i + 1..].trim_ascii().to_vec()))
                        })
                        .collect();
                    let want: usize = headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| String::from_utf8_lossy(v).parse().ok())
                        .unwrap_or(0);
                    let mut body = raw[head_end..].to_vec();
                    while body.len() < want {
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        body.extend_from_slice(&buf[..n]);
                    }
                    log.lock().unwrap().push(Seen { method, headers, body });
                    let _ = sock.write_all(response.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (url, seen)
    }

    const CREATED: &str = "HTTP/1.1 201 Created\r\nLocation: /files/abc.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    /// The test endpoints are on loopback, which is only allowed as the IRC server's own host.
    fn cfg() -> ServerConfig {
        ServerConfig { id: "s".into(), host: "127.0.0.1".into(), nick: "ember".into(), tls: false, ..Default::default() }
    }

    #[tokio::test]
    async fn a_server_behind_a_proxy_does_not_upload_around_it() {
        let (url, seen) = host(CREATED).await;
        let mut s = cfg();
        s.proxy.kind = crate::config::ProxyKind::Socks5;
        let err = upload(&s, &url, "a.txt", "", b"hi".to_vec()).await.unwrap_err();
        assert!(err.to_string().contains("proxy"), "{err}");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_endpoint_on_a_private_address_is_refused_unless_it_is_the_irc_server_itself() {
        let (url, seen) = host(CREATED).await;
        let elsewhere = ServerConfig { host: "irc.example".into(), sasl_password: "pw".into(), ..cfg() };
        let port = reqwest::Url::parse(&url).unwrap().port().unwrap();
        for endpoint in
            [url.clone(), format!("http://localhost:{port}/up"), "http://10.0.0.1/up".into(), "http://[::1]/up".into(), "http://192.168.1.10/up".into()]
        {
            let err = upload(&elsewhere, &endpoint, "a", "", vec![1]).await.unwrap_err();
            assert!(err.to_string().contains("private or local network"), "{endpoint}: {err}");
        }
        assert!(seen.lock().unwrap().is_empty(), "nothing reached the endpoint");
        // The same address as the IRC server, however the two are written.
        for irc in ["127.0.0.1", " 127.0.0.1. "] {
            upload(&ServerConfig { host: irc.into(), ..cfg() }, &url, "a", "", vec![1]).await.unwrap();
        }
        assert_eq!(seen.lock().unwrap().len(), 2);
        let named = |h: &str| ServerConfig { host: h.into(), ..cfg() };
        let at = |u: &str| reqwest::Url::parse(u).unwrap();
        assert!(is_irc_host(&at("https://Bouncer.LAN:8080/up"), &named("bouncer.lan")));
        assert!(is_irc_host(&at("http://[fd00::1]/up"), &named("fd00::1")));
        assert!(!is_irc_host(&at("http://files.lan/up"), &named("bouncer.lan")));
        assert!(!is_irc_host(&at("http://10.0.0.1/up"), &named("")));
        // A public name could be answered with a LAN address by whoever runs its DNS.
        assert!(!is_irc_host(&at("http://irc.example.com:6379/up"), &named("irc.example.com")));
        assert!(!is_irc_host(&at("http://bouncer/up"), &named("bouncer")), "a search suffix could make it anyone's");
        assert!(is_irc_host(&at("http://bouncer.local/up"), &named("bouncer.local")));
        assert!(is_irc_host(&at("http://10.0.0.5/up"), &named("10.0.0.5")));
    }

    #[tokio::test]
    async fn a_file_is_sent_from_disk_with_its_length() {
        let (url, seen) = host(CREATED).await;
        let dir = crate::test_util::TempDir::new();
        let path = dir.path().join("big.bin");
        let bytes: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let body = Payload::open(&path).await.unwrap();
        assert!(matches!(body, Payload::File { len, .. } if len == bytes.len() as u64), "not read into memory");
        upload(&cfg(), &url, "big.bin", "", body).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].text("content-length"), Some(bytes.len().to_string()));
        assert!(seen[0].header("transfer-encoding").is_none());
        assert!(seen[0].body == bytes, "the file arrived whole");
    }

    #[tokio::test]
    async fn files_over_the_limit_and_things_that_are_not_files_are_refused_before_anything_is_sent() {
        let dir = crate::test_util::TempDir::new();
        let path = dir.path().join("disk.iso");
        std::fs::write(&path, vec![0u8; 3 * 1024 * 1024]).unwrap();
        let err = Payload::open_within(&path, 2 * 1024 * 1024).await.err().unwrap();
        assert_eq!(err.to_string(), "disk.iso is too large to upload (3 MB; the limit is 2 MB)");
        assert!(Payload::open_within(&path, 3 * 1024 * 1024).await.is_ok(), "the limit itself is allowed");
        assert!(within("x", MAX_UPLOAD + 1, MAX_UPLOAD).is_err() && within("x", MAX_UPLOAD, MAX_UPLOAD).is_ok());
        let err = Payload::open(dir.path()).await.err().unwrap();
        assert!(format!("{err:#}").contains("not a file") || format!("{err:#}").contains("could not open"), "{err:#}");
        let err = Payload::open(&dir.path().join("missing.txt")).await.err().unwrap();
        assert!(format!("{err:#}").starts_with("could not open missing.txt"), "{err:#}");
    }

    #[tokio::test]
    async fn a_password_is_not_sent_to_a_plaintext_endpoint_of_a_tls_server() {
        let (url, seen) = host(CREATED).await;
        let tls = ServerConfig { tls: true, sasl_password: "pw".into(), ..cfg() };
        let err = upload(&tls, &url, "a", "", vec![]).await.unwrap_err();
        assert!(err.to_string().contains("not encrypted"), "{err}");
        assert!(seen.lock().unwrap().is_empty());
        // Without a password there is nothing to protect.
        upload(&ServerConfig { tls: true, ..cfg() }, &url, "a", "", vec![]).await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn only_http_endpoints_are_used() {
        let err = upload(&cfg(), "file:///etc/passwd", "a", "", vec![]).await.unwrap_err();
        assert!(err.to_string().contains("not supported"), "{err}");
        assert!(upload(&cfg(), "not a url", "a", "", vec![]).await.is_err());
    }

    #[tokio::test]
    async fn posts_the_file_and_resolves_the_location_against_the_endpoint() {
        let (url, seen) = host(CREATED).await;
        let got = upload(&cfg(), &url, "a.png", "image/png", vec![1, 2, 3]).await.unwrap();
        assert_eq!(got, reqwest::Url::parse(&url).unwrap().join("/files/abc.png").unwrap().to_string());
        let seen = seen.lock().unwrap();
        let s = &seen[0];
        assert_eq!(s.method, "POST");
        assert_eq!(s.text("content-type").as_deref(), Some("image/png"));
        assert_eq!(s.text("content-disposition").as_deref(), Some("attachment; filename=\"a.png\""));
        assert_eq!(s.body, [1, 2, 3]);
        assert!(s.header("authorization").is_none());
    }

    #[tokio::test]
    async fn absolute_location_headers_are_kept() {
        let (url, _) = host("HTTP/1.1 201 Created\r\nLocation: https://files.example/x/y.png\r\nContent-Length: 0\r\n\r\n").await;
        assert_eq!(upload(&cfg(), &url, "y.png", "image/png", vec![]).await.unwrap(), "https://files.example/x/y.png");
    }

    #[tokio::test]
    async fn authenticates_with_the_sasl_login_when_there_is_one_else_the_server_password() {
        let (url, seen) = host(CREATED).await;
        let basic = |u: &str, p: &str| format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")));
        let plain = ServerConfig { sasl: crate::config::SaslMechanism::Plain, sasl_username: "acct".into(), sasl_password: "pw1".into(), ..cfg() };
        upload(&plain, &url, "f", "", vec![]).await.unwrap();
        // The SASL username defaults to the nick.
        upload(&ServerConfig { sasl_password: "pw2".into(), ..cfg() }, &url, "f", "", vec![]).await.unwrap();
        upload(&ServerConfig { username: "u".into(), password: "serverpw".into(), ..cfg() }, &url, "f", "", vec![]).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].text("authorization"), Some(basic("acct", "pw1")));
        assert_eq!(seen[1].text("authorization"), Some(basic("ember", "pw2")));
        assert_eq!(seen[2].text("authorization"), Some(basic("u", "serverpw")));
        // An empty content type becomes a generic one.
        assert_eq!(seen[2].text("content-type").as_deref(), Some("application/octet-stream"));
    }

    #[tokio::test]
    async fn file_names_are_cleaned_of_quotes_and_control_characters_and_keep_their_utf8_bytes() {
        let (url, seen) = host(CREATED).await;
        upload(&cfg(), &url, "we\"ird\r\nna\0me caf\u{e9}\u{2603}\u{85}.txt", "text/plain", vec![]).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].header("content-disposition").unwrap(), "attachment; filename=\"weirdname caf\u{e9}\u{2603}.txt\"".as_bytes());
    }

    #[tokio::test]
    async fn a_rejection_carries_the_status_and_the_server_text() {
        let (url, _) = host("HTTP/1.1 413 Payload Too Large\r\nContent-Length: 17\r\nConnection: close\r\n\r\n quota exceeded \n").await;
        let err = upload(&cfg(), &url, "a", "", vec![]).await.unwrap_err();
        assert_eq!(err.to_string(), "upload rejected (413 Payload Too Large): quota exceeded");
    }

    #[tokio::test]
    async fn a_missing_location_is_an_error() {
        let (url, _) = host("HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n").await;
        let err = upload(&cfg(), &url, "a", "", vec![]).await.unwrap_err();
        assert_eq!(err.to_string(), "server did not return a file URL");
    }

    #[tokio::test]
    async fn redirects_are_not_followed_so_credentials_stay_put() {
        let (other, other_seen) = host(CREATED).await;
        let (url, _) = host(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {other}\r\nContent-Length: 0\r\n\r\n")).await;
        let err = upload(&ServerConfig { sasl_password: "pw".into(), ..cfg() }, &url, "a", "", vec![]).await.unwrap_err();
        assert!(err.to_string().starts_with("upload rejected (307"), "{err}");
        assert!(other_seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn connection_failures_are_labelled() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/up", listener.local_addr().unwrap());
        drop(listener);
        let err = upload(&cfg(), &url, "a", "", vec![]).await.unwrap_err();
        assert!(format!("{err:#}").starts_with("upload failed:"), "{err:#}");
    }

    #[test]
    fn guess_type_maps_known_extensions_case_insensitively_and_defaults_to_binary() {
        assert_eq!(guess_type("a.PNG"), "image/png");
        assert_eq!(guess_type("a.jpeg"), "image/jpeg");
        assert_eq!(guess_type("notes.log"), "text/plain; charset=utf-8");
        assert_eq!(guess_type("clip.webm"), "video/webm");
        assert_eq!(guess_type("x.tar.gz"), "application/octet-stream");
        assert_eq!(guess_type("noext"), "application/octet-stream");
    }
}
