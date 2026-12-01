//! Byte transports for IRC: plain TCP, TLS, and WebSocket (over either).
//!
//! Every transport is reduced to a line reader and a line writer so the
//! protocol layer never cares how bytes travel.

use crate::config::{normalize_fingerprint, ProxyConfig, ProxyKind, ServerConfig};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::WebSocketStream;

const MAX_LINE: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
/// Precedes the fingerprint in the error for a certificate that was refused,
/// which is where the server form finds the one to offer.
const FINGERPRINT_MARK: &str = "certificate SHA-256 fingerprint: ";

pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}
type BoxStream = Box<dyn AsyncStream>;

#[derive(Debug, Clone)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub accept_invalid_certs: bool,
    /// When set, speak IRC over WebSocket at this path.
    pub websocket_path: Option<String>,
    /// PEM file with a client certificate and key to present (CertFP).
    pub client_cert: Option<String>,
    /// Reach the server through this proxy, which also resolves its name.
    pub proxy: Option<ProxyConfig>,
    /// SHA-256 of the one certificate the server may present. It replaces
    /// chain validation, and wins over `accept_invalid_certs`.
    pub pinned_cert: Option<String>,
    pub fallback: Fallback,
}

impl Endpoint {
    /// Where and how to reach a server. `tls` and `port` are passed in because
    /// an STS policy can override the configured ones; everything else, the
    /// proxy and the pin included, is the same for every attempt.
    pub fn for_server(s: &ServerConfig, tls: bool, port: u16) -> Endpoint {
        let client_cert = s.client_cert.trim();
        let pin = s.pinned_cert_sha256.trim();
        Endpoint {
            host: s.host.trim().to_string(),
            port,
            tls,
            accept_invalid_certs: s.accept_invalid_certs,
            websocket_path: s.websocket.then(|| s.websocket_path.clone()),
            client_cert: (tls && !client_cert.is_empty()).then(|| client_cert.to_string()),
            proxy: (!s.proxy.is_none()).then(|| s.proxy.clone()),
            pinned_cert: (!pin.is_empty()).then(|| pin.to_string()),
            fallback: Fallback::for_label(&s.fallback_encoding).unwrap_or_default(),
        }
    }
}

/// How to read a line that is not valid UTF-8.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Fallback(Option<&'static encoding_rs::Encoding>);

impl Fallback {
    /// The encoding a label names; an empty one is ISO-8859-1. `None` for a
    /// label that names nothing usable.
    pub fn for_label(label: &str) -> Option<Fallback> {
        let label = label.trim();
        // The encoding standard reads these labels as windows-1252. Here they
        // mean the real thing, byte for code point, as Hearth always decoded.
        if label.is_empty() || ["iso-8859-1", "iso8859-1", "latin1", "latin-1"].iter().any(|l| label.eq_ignore_ascii_case(l)) {
            return Some(Fallback(None));
        }
        // Lines are split on bytes, which needs ASCII to mean ASCII.
        encoding_rs::Encoding::for_label(label.as_bytes()).filter(|e| e.is_ascii_compatible()).map(|e| Fallback(Some(e)))
    }

    /// IRC has no mandated encoding; prefer UTF-8.
    fn decode(self, bytes: &[u8]) -> String {
        match (std::str::from_utf8(bytes), self.0) {
            (Ok(s), _) => s.to_string(),
            (Err(_), None) => bytes.iter().map(|&b| b as char).collect(),
            (Err(_), Some(encoding)) => encoding.decode_without_bom_handling(bytes).0.into_owned(),
        }
    }
}

/// The fingerprint of the certificate a failed connection was offered, when
/// the error carries one: the certificate did not validate, or is not the pinned one.
pub fn offered_fingerprint(error: &str) -> Option<&str> {
    let rest = &error[error.find(FINGERPRINT_MARK)? + FINGERPRINT_MARK.len()..];
    rest.get(..64).filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub enum LineReader {
    /// `partial` holds a line still arriving. It lives here rather than in the
    /// read future because the actor races reads against commands and timers,
    /// and a cancelled read must not drop bytes it already consumed.
    Raw {
        reader: BufReader<ReadHalf<BoxStream>>,
        partial: Vec<u8>,
        fallback: Fallback,
    },
    Ws(SplitStream<WebSocketStream<BoxStream>>, Fallback),
}

pub enum LineWriter {
    Raw(WriteHalf<BoxStream>),
    Ws(SplitSink<WebSocketStream<BoxStream>, WsMessage>),
}

pub async fn connect(ep: &Endpoint) -> Result<(LineReader, LineWriter)> {
    // A certificate that cannot be read is the user's to fix; say so before
    // opening a connection that would only be dropped.
    // A pin is a promise about who answers; over plaintext nothing could keep it.
    if !ep.tls && ep.pinned_cert.is_some() {
        bail!("a pinned certificate needs TLS; turn TLS on for this server or remove the pin");
    }
    let tls = if ep.tls {
        let identity = match &ep.client_cert {
            Some(path) => Some(load_identity(path)?),
            None => None,
        };
        let trust = match &ep.pinned_cert {
            Some(pin) => Trust::Pin(parse_pin(pin)?),
            None if ep.accept_invalid_certs => Trust::Anything,
            None => Trust::Chain(system_roots().await),
        };
        Some((trust, identity))
    } else {
        None
    };
    connect_with(ep, tls).await
}

async fn connect_with(ep: &Endpoint, tls: Option<(Trust, Option<Identity>)>) -> Result<(LineReader, LineWriter)> {
    let connector = match tls {
        Some((trust, identity)) => Some(tls_config(trust, identity)?),
        None => None,
    };
    let tcp = match &ep.proxy {
        Some(proxy) => through_proxy(proxy, &ep.host, ep.port).await?,
        None => open_tcp(&ep.host, ep.port).await?,
    };

    let stream: BoxStream = match connector {
        Some((config, verifier)) => {
            let name = ServerName::try_from(ep.host.clone()).context("invalid TLS server name")?;
            let tls = tokio::time::timeout(TIMEOUT, TlsConnector::from(config).connect(name, tcp)).await.map_err(|_| anyhow!("TLS handshake timed out"))?;
            // The fingerprint goes in the error so the user can decide to trust
            // that one certificate instead of turning verification off.
            let tls = tls.map_err(|e| match verifier.rejected.lock().unwrap().take() {
                Some((fingerprint, true)) => anyhow!("the server's certificate changed: it is not the pinned one ({FINGERPRINT_MARK}{fingerprint})"),
                Some((fingerprint, false)) => anyhow!("{e} ({FINGERPRINT_MARK}{fingerprint})"),
                None => anyhow!(e),
            });
            Box::new(tls.context("TLS handshake failed")?)
        }
        None => Box::new(tcp),
    };

    match &ep.websocket_path {
        Some(path) => {
            let scheme = if ep.tls { "wss" } else { "ws" };
            let path = if path.starts_with('/') { path.clone() } else { format!("/{path}") };
            let url = format!("{scheme}://{}:{}{}", ep.host, ep.port, path);
            let mut req = url.into_client_request()?;
            req.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static("text.ircv3.net, binary.ircv3.net"));
            let mut config = WebSocketConfig::default();
            config.max_message_size = Some(MAX_LINE);
            let (ws, _) = tokio_tungstenite::client_async_with_config(req, stream, Some(config)).await.context("WebSocket handshake failed")?;
            let (sink, stream) = ws.split();
            Ok((LineReader::Ws(stream, ep.fallback), LineWriter::Ws(sink)))
        }
        None => {
            let (r, w) = tokio::io::split(stream);
            Ok((LineReader::Raw { reader: BufReader::new(r), partial: Vec::new(), fallback: ep.fallback }, LineWriter::Raw(w)))
        }
    }
}

async fn open_tcp(host: &str, port: u16) -> Result<TcpStream> {
    let tcp = tokio::time::timeout(TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| anyhow!("timed out connecting to {host}:{port}"))?
        .with_context(|| format!("could not reach {host}:{port}"))?;
    tcp.set_nodelay(true).ok();
    // After sleep or a network change the peer may be gone without a FIN or a
    // reset; probing lets the kernel fail the socket well before the IRC ping would.
    let keepalive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(15));
    socket2::SockRef::from(&tcp).set_tcp_keepalive(&keepalive).ok();
    Ok(tcp)
}

/// A connection to `host:port` made by the proxy. The name is sent as it is
/// and never resolved here, so the proxy sees `.onion` names and no DNS query
/// leaves this machine.
async fn through_proxy(proxy: &ProxyConfig, host: &str, port: u16) -> Result<TcpStream> {
    let mut tcp = open_tcp(proxy.host.trim(), proxy.port).await.context("connecting to the proxy")?;
    let handshake = async {
        match proxy.kind {
            ProxyKind::Http => http_connect(&mut tcp, proxy, host, port).await,
            _ => socks5(&mut tcp, proxy, host, port).await,
        }
    };
    tokio::time::timeout(TIMEOUT, handshake).await.map_err(|_| anyhow!("the proxy did not answer in time"))?.context("proxy")?;
    Ok(tcp)
}

/// RFC 1928, with the username/password method of RFC 1929.
async fn socks5(tcp: &mut TcpStream, proxy: &ProxyConfig, host: &str, port: u16) -> Result<()> {
    let (user, pass) = (proxy.username.as_bytes(), proxy.password.as_bytes());
    let login = !user.is_empty() || !pass.is_empty();
    if user.len() > 255 || pass.len() > 255 {
        bail!("the username and password may be 255 bytes at most");
    }
    tcp.write_all(if login { &[5, 2, 0, 2] } else { &[5, 1, 0] }).await?;
    let mut chosen = [0u8; 2];
    tcp.read_exact(&mut chosen).await.context("no answer")?;
    match chosen {
        [5, 0] => {}
        [5, 2] if login => {
            let mut auth = vec![1, user.len() as u8];
            auth.extend_from_slice(user);
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass);
            tcp.write_all(&auth).await?;
            let mut status = [0u8; 2];
            tcp.read_exact(&mut status).await?;
            if status[1] != 0 {
                bail!("the username or password was rejected");
            }
        }
        [5, _] => bail!("it wants a login{}", if login { " of another kind" } else { "; set a username and password" }),
        _ => bail!("not a SOCKS5 proxy"),
    }

    let mut request = vec![5, 1, 0];
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            request.push(1);
            request.extend_from_slice(&ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            request.push(4);
            request.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            let name = host.as_bytes();
            if name.is_empty() || name.len() > 255 {
                bail!("the host name is too long for SOCKS5");
            }
            request.push(3);
            request.push(name.len() as u8);
            request.extend_from_slice(name);
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    tcp.write_all(&request).await?;

    let mut reply = [0u8; 4];
    tcp.read_exact(&mut reply).await.context("no answer")?;
    if reply[0] != 5 {
        bail!("not a SOCKS5 proxy");
    }
    if reply[1] != 0 {
        let why = match reply[1] {
            2 => "not allowed by its rules",
            3 => "network unreachable",
            4 => "host unreachable",
            5 => "connection refused",
            6 => "timed out",
            _ => "it failed",
        };
        bail!("could not reach {host}:{port} ({why})");
    }
    // The address it bound: of no use, but it has to be read off the stream.
    let rest = match reply[3] {
        1 => 4,
        4 => 16,
        3 => tcp.read_u8().await? as usize,
        _ => bail!("not a SOCKS5 proxy"),
    };
    let mut bound = [0u8; 257];
    tcp.read_exact(&mut bound[..rest + 2]).await?;
    Ok(())
}

async fn http_connect(tcp: &mut TcpStream, proxy: &ProxyConfig, host: &str, port: u16) -> Result<()> {
    // The values go into a header block as they are.
    if host.is_empty() || host.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        bail!("invalid host name");
    }
    let target = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if !proxy.username.is_empty() || !proxy.password.is_empty() {
        let login = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", proxy.username, proxy.password));
        request.push_str(&format!("Proxy-Authorization: Basic {login}\r\n"));
    }
    request.push_str("\r\n");
    tcp.write_all(request.as_bytes()).await?;

    // A byte at a time: whatever follows the blank line belongs to the server.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= 8192 {
            bail!("its answer is too long");
        }
        head.push(tcp.read_u8().await.context("no answer")?);
    }
    let head = String::from_utf8_lossy(&head);
    let status = head.lines().next().unwrap_or_default();
    match status.split(' ').nth(1) {
        Some(code) if status.starts_with("HTTP/1.") && code.len() == 3 && code.starts_with('2') => Ok(()),
        Some("407") => bail!("the username or password was rejected"),
        _ => bail!("could not reach {target} ({status})"),
    }
}

impl LineReader {
    /// Next complete line without its terminator. `None` means the peer closed.
    pub async fn next_line(&mut self) -> Result<Option<String>> {
        match self {
            LineReader::Raw { reader, partial, fallback } => read_raw_line(reader, partial, *fallback).await,
            LineReader::Ws(s, fallback) => loop {
                match s.next().await {
                    None => return Ok(None),
                    Some(Err(e)) => return Err(e.into()),
                    Some(Ok(WsMessage::Text(t))) => return Ok(Some(t.as_str().trim_end().to_string())),
                    Some(Ok(WsMessage::Binary(b))) => return Ok(Some(fallback.decode(&b).trim_end().to_string())),
                    Some(Ok(WsMessage::Close(_))) => return Ok(None),
                    Some(Ok(_)) => continue,
                }
            },
        }
    }
}

/// The next non-empty line. The buffer is bounded as it fills, not once a
/// line is complete, so a peer that never sends a newline cannot grow it.
async fn read_raw_line(r: &mut BufReader<ReadHalf<BoxStream>>, buf: &mut Vec<u8>, fallback: Fallback) -> Result<Option<String>> {
    loop {
        let chunk = r.fill_buf().await?;
        let ended = chunk.is_empty();
        let (take, complete) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        buf.extend_from_slice(&chunk[..take]);
        r.consume(take);
        if buf.len() > MAX_LINE {
            return Err(anyhow!("line exceeds {MAX_LINE} bytes"));
        }
        // At the end of the stream a last line without a terminator still counts.
        if complete || ended {
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            if !buf.is_empty() {
                let line = fallback.decode(buf);
                buf.clear();
                return Ok(Some(line));
            }
            if ended {
                return Ok(None);
            }
        }
    }
}

impl LineWriter {
    pub async fn send_line(&mut self, line: &str) -> Result<()> {
        match self {
            LineWriter::Raw(w) => {
                let mut buf = Vec::with_capacity(line.len() + 2);
                buf.extend_from_slice(line.as_bytes());
                buf.extend_from_slice(b"\r\n");
                w.write_all(&buf).await?;
                w.flush().await?;
            }
            LineWriter::Ws(s) => s.send(WsMessage::text(line)).await?,
        }
        Ok(())
    }

    pub async fn close(&mut self) {
        match self {
            LineWriter::Raw(w) => {
                let _ = w.shutdown().await;
            }
            LineWriter::Ws(s) => {
                let _ = s.close().await;
            }
        }
    }
}

type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

/// Read a certificate chain and private key from one PEM file.
pub fn load_identity(path: &str) -> Result<Identity> {
    let certs = CertificateDer::pem_file_iter(path)
        .with_context(|| format!("could not read client certificate {path}"))?
        .collect::<Result<Vec<_>, _>>()
        .context("invalid client certificate")?;
    if certs.is_empty() {
        return Err(anyhow!("{path} contains no certificate"));
    }
    let key = PrivateKeyDer::from_pem_file(path).context("client certificate file has no usable private key")?;
    Ok((certs, key))
}

/// What makes a server's certificate acceptable.
enum Trust {
    /// A chain to one of these roots, for the name connected to.
    Chain(Arc<rustls::RootCertStore>),
    /// Being exactly this certificate, by SHA-256.
    Pin([u8; 32]),
    Anything,
}

fn parse_pin(hex: &str) -> Result<[u8; 32]> {
    let hex = normalize_fingerprint(hex).ok_or_else(|| anyhow!("the pinned certificate fingerprint is not a SHA-256 hash"))?;
    let mut pin = [0u8; 32];
    for (byte, pair) in pin.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    Ok(pin)
}

/// The bundled roots plus the ones this machine trusts, so a company or
/// home-made authority installed in the system works here too.
fn roots_with(native: impl IntoIterator<Item = CertificateDer<'static>>) -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots.add_parsable_certificates(native);
    roots
}

/// Read once: on some systems the store is slow to enumerate.
async fn system_roots() -> Arc<rustls::RootCertStore> {
    static ROOTS: tokio::sync::OnceCell<Arc<rustls::RootCertStore>> = tokio::sync::OnceCell::const_new();
    let load = || async {
        let native = tokio::task::spawn_blocking(|| {
            let found = rustls_native_certs::load_native_certs();
            for e in &found.errors {
                log::debug!("reading the system's root certificates: {e}");
            }
            found.certs
        });
        Arc::new(roots_with(native.await.unwrap_or_default()))
    };
    ROOTS.get_or_init(load).await.clone()
}

fn tls_config(trust: Trust, identity: Option<Identity>) -> Result<(Arc<rustls::ClientConfig>, Arc<Verifier>)> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let chain = match &trust {
        Trust::Chain(roots) => {
            Some(WebPkiServerVerifier::builder_with_provider(roots.clone(), provider.clone()).build().context("no usable root certificates")?)
        }
        _ => None,
    };
    let verifier = Arc::new(Verifier { trust, chain, provider: provider.clone(), rejected: Mutex::new(None) });
    let builder = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().expect("default TLS versions");
    let builder = builder.dangerous().with_custom_certificate_verifier(verifier.clone());
    let config = match identity {
        Some((certs, key)) => builder.with_client_auth_cert(certs, key).context("unusable client certificate")?,
        None => builder.with_no_client_auth(),
    };
    Ok((Arc::new(config), verifier))
}

#[derive(Debug)]
struct Verifier {
    trust: Trust,
    chain: Option<Arc<WebPkiServerVerifier>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
    /// The fingerprint of a certificate that was refused, and whether it was
    /// refused for not being the pinned one.
    rejected: Mutex<Option<(String, bool)>>,
}

impl std::fmt::Debug for Trust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Trust::Chain(_) => "Chain",
            Trust::Pin(_) => "Pin",
            Trust::Anything => "Anything",
        })
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let seen = Sha256::digest(cert);
        let refuse = |changed, e| {
            let hex = seen.iter().map(|b| format!("{b:02x}")).collect();
            *self.rejected.lock().unwrap() = Some((hex, changed));
            Err(e)
        };
        match (&self.trust, &self.chain) {
            (Trust::Anything, _) => Ok(ServerCertVerified::assertion()),
            // The handshake signature still proves the server holds this certificate's key.
            (Trust::Pin(pin), _) if seen.as_slice() == pin => Ok(ServerCertVerified::assertion()),
            (Trust::Pin(_), _) => refuse(true, rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)),
            (Trust::Chain(_), Some(chain)) => chain.verify_server_cert(cert, intermediates, name, ocsp, now).or_else(|e| refuse(false, e)),
            (Trust::Chain(_), None) => refuse(false, rustls::Error::General("no verifier".into())),
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    async fn listen() -> (TcpListener, Endpoint) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ep = Endpoint {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            tls: false,
            accept_invalid_certs: false,
            websocket_path: None,
            client_cert: None,
            proxy: None,
            pinned_cert: None,
            fallback: Fallback::default(),
        };
        (listener, ep)
    }

    #[tokio::test]
    async fn raw_lines_are_split_trimmed_and_decoded() {
        let (listener, ep) = listen().await;
        let (client, server) = tokio::join!(connect(&ep), listener.accept());
        let (mut reader, mut writer) = client.unwrap();
        let (mut sock, _) = server.unwrap();

        sock.write_all(b"PING a\r\n\r\n\nPING b\n:x PRIVMSG #a :caf\xe9\r\n:x PRIVMSG #a :caf\xc3\xa9\r\nPARTIAL").await.unwrap();
        sock.shutdown().await.unwrap();
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PING a"));
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PING b"));
        // Invalid UTF-8 falls back to Latin-1.
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":x PRIVMSG #a :café"));
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":x PRIVMSG #a :café"));
        // A final line without a terminator still counts.
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PARTIAL"));
        assert_eq!(reader.next_line().await.unwrap(), None);

        writer.send_line("NICK me").await.unwrap();
        writer.close().await;
        let mut got = String::new();
        sock.read_to_string(&mut got).await.unwrap();
        assert_eq!(got, "NICK me\r\n");
    }

    #[tokio::test]
    async fn a_pin_without_tls_does_not_connect_in_plaintext() {
        let (_listener, mut ep) = listen().await;
        ep.pinned_cert = Some("ab".repeat(32));
        let err = connect(&ep).await.err().expect("refused");
        assert!(err.to_string().contains("needs TLS"), "{err}");
    }

    #[tokio::test]
    async fn overlong_lines_are_rejected() {
        let (listener, ep) = listen().await;
        let (client, server) = tokio::join!(connect(&ep), listener.accept());
        let (mut reader, _writer) = client.unwrap();
        let (mut sock, _) = server.unwrap();
        tokio::spawn(async move {
            let _ = sock.write_all(&vec![b'a'; MAX_LINE + 10]).await;
            let _ = sock.write_all(b"\r\n").await;
            let _ = sock.shutdown().await;
        });
        assert!(reader.next_line().await.is_err());
    }

    #[tokio::test]
    async fn websocket_frames_are_lines() {
        let (listener, mut ep) = listen().await;
        ep.websocket_path = Some("irc".into());
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            // The callback's signature is tungstenite's, large error type and all.
            #[allow(clippy::result_large_err)]
            let pick = |req: &Request, mut resp: Response| {
                assert_eq!(req.uri().path(), "/irc");
                let offered = req.headers()["Sec-WebSocket-Protocol"].to_str().unwrap();
                assert!(offered.contains("text.ircv3.net"), "{offered}");
                resp.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static("text.ircv3.net"));
                Ok(resp)
            };
            let mut ws = tokio_tungstenite::accept_hdr_async(sock, pick).await.unwrap();
            ws.send(WsMessage::text("PING a\r\n")).await.unwrap();
            ws.send(WsMessage::Ping(vec![1].into())).await.unwrap();
            ws.send(WsMessage::binary(b"PING b".to_vec())).await.unwrap();
            // The client answers our ping on its own; skip to its text.
            let got = loop {
                match ws.next().await.unwrap().unwrap() {
                    WsMessage::Pong(_) => continue,
                    other => break other,
                }
            };
            ws.close(None).await.unwrap();
            got
        });
        let (mut reader, mut writer) = connect(&ep).await.unwrap();
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PING a"));
        // Control frames are skipped.
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PING b"));
        writer.send_line("PONG a").await.unwrap();
        assert_eq!(reader.next_line().await.unwrap(), None);
        assert_eq!(server.await.unwrap(), WsMessage::text("PONG a"));
    }

    #[tokio::test]
    async fn unreachable_hosts_name_the_address() {
        let (listener, ep) = listen().await;
        drop(listener);
        let err = connect(&ep).await.err().expect("nothing listens there");
        assert!(format!("{err:#}").contains(&format!("could not reach 127.0.0.1:{}", ep.port)), "{err:#}");
    }

    #[tokio::test]
    async fn the_socket_probes_an_idle_link() {
        let (listener, ep) = listen().await;
        let tcp = open_tcp(&ep.host, ep.port).await.unwrap();
        assert!(socket2::SockRef::from(&tcp).keepalive().unwrap());
        assert!(tcp.nodelay().unwrap());
        drop(listener);
    }

    #[test]
    fn client_certificates_must_contain_a_certificate() {
        let err = load_identity("/nonexistent/hearth-cert.pem").err().unwrap();
        assert!(format!("{err:#}").contains("could not read client certificate"));
        let path = std::env::temp_dir().join(format!("hearth-empty-{}.pem", std::process::id()));
        std::fs::write(&path, "not a pem file\n").unwrap();
        let err = load_identity(path.to_str().unwrap()).err().unwrap();
        std::fs::remove_file(&path).ok();
        assert!(format!("{err:#}").contains("contains no certificate"), "{err:#}");
    }

    #[tokio::test]
    async fn ending_with_unread_input_half_closes_instead_of_resetting() {
        // A reset makes Windows discard what the peer has not read yet, such as a QUIT.
        let (listener, ep) = listen().await;
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            sock.write_all(b":srv 001 me :Welcome\r\n:srv 422 me :No MOTD\r\n").await.unwrap();
            let mut got = String::new();
            let read = sock.read_to_string(&mut got).await;
            sock.shutdown().await.ok();
            (got, read.is_ok())
        });
        let (mut reader, mut writer) = connect(&ep).await.unwrap();
        writer.send_line("QUIT :bye").await.unwrap();
        writer.close().await;
        // The welcome is still unread; draining it is what lets the QUIT through.
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":srv 001 me :Welcome"));
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":srv 422 me :No MOTD"));
        assert_eq!(reader.next_line().await.unwrap(), None);
        assert_eq!(server.await.unwrap(), ("QUIT :bye\r\n".to_string(), true));
    }

    #[tokio::test]
    async fn a_long_line_split_over_many_reads_is_still_one_line() {
        let (listener, ep) = listen().await;
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            sock.write_all(format!(":x PRIVMSG #a :{}", "a".repeat(400)).as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            sock.write_all(format!("{}\r\n", "b".repeat(400)).as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
        });
        let (mut reader, _writer) = connect(&ep).await.unwrap();
        let line = reader.next_line().await.unwrap().unwrap();
        assert_eq!(line, format!(":x PRIVMSG #a :{}{}", "a".repeat(400), "b".repeat(400)));
    }

    #[tokio::test]
    async fn a_read_cancelled_mid_line_keeps_what_it_had_read() {
        // The actor's select! drops a pending read whenever a command or timer wins.
        let (listener, ep) = listen().await;
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            sock.write_all(b":alice!u@h PRIVMSG #hearth :hel").await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            sock.write_all(b"lo\r\n").await.unwrap();
            sock.shutdown().await.unwrap();
        });
        let (mut reader, _writer) = connect(&ep).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(50), reader.next_line()).await.is_err(), "the first read is still waiting");
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":alice!u@h PRIVMSG #hearth :hello"));
    }

    #[tokio::test]
    async fn a_line_that_never_ends_is_refused_while_it_is_still_arriving() {
        // The limit holds on what is buffered, not on a line that was completed.
        let (listener, ep) = listen().await;
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let chunk = vec![b'a'; 16 * 1024];
            for _ in 0..8 {
                if sock.write_all(&chunk).await.is_err() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let (mut reader, _writer) = connect(&ep).await.unwrap();
        let err = tokio::time::timeout(Duration::from_secs(5), reader.next_line()).await.expect("no newline was ever sent").unwrap_err();
        assert!(err.to_string().contains("line exceeds"), "{err}");
    }

    #[tokio::test]
    async fn a_large_write_that_backs_up_the_socket_still_arrives_whole() {
        let (listener, ep) = listen().await;
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut all = Vec::new();
            sock.read_to_end(&mut all).await.unwrap();
            all.len()
        });
        let (_reader, mut writer) = connect(&ep).await.unwrap();
        let line = "x".repeat(60_000);
        for _ in 0..150 {
            writer.send_line(&line).await.unwrap();
        }
        writer.close().await;
        assert_eq!(server.await.unwrap(), 150 * 60_002);
    }

    #[tokio::test]
    async fn the_peer_dropping_the_link_is_reported_as_the_end() {
        let (listener, ep) = listen().await;
        let (client, server) = tokio::join!(connect(&ep), listener.accept());
        let (mut reader, _writer) = client.unwrap();
        drop(server.unwrap());
        assert_eq!(reader.next_line().await.unwrap(), None);
        assert_eq!(reader.next_line().await.unwrap(), None, "and stays ended");
    }

    #[tokio::test]
    async fn an_unreachable_websocket_names_the_failure() {
        let (listener, mut ep) = listen().await;
        ep.websocket_path = Some("/irc".into());
        drop(listener);
        let err = connect(&ep).await.err().expect("nothing listens there");
        assert!(format!("{err:#}").contains("could not reach"), "{err:#}");
        // And one that answers without upgrading is a handshake failure.
        let (listener, ep) = {
            let (l, mut ep) = listen().await;
            ep.websocket_path = Some("/irc".into());
            (l, ep)
        };
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
        });
        let err = connect(&ep).await.err().expect("not a websocket");
        assert!(format!("{err:#}").contains("WebSocket handshake failed"), "{err:#}");
    }

    mod tls {
        use super::*;
        use rustls::pki_types::PrivatePkcs8KeyDer;
        use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
        use rustls::DistinguishedName;
        use tokio_rustls::TlsAcceptor;

        /// Accepts any client certificate; the tests look at what it was.
        #[derive(Debug)]
        struct AnyClient(Arc<rustls::crypto::CryptoProvider>);

        impl ClientCertVerifier for AnyClient {
            fn root_hint_subjects(&self) -> &[DistinguishedName] {
                &[]
            }
            fn verify_client_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, rustls::Error> {
                Ok(ClientCertVerified::assertion())
            }
            fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
                rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
            }
            fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
                rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
            }
            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                self.0.signature_verification_algorithms.supported_schemes()
            }
        }

        fn acceptor(ask_for_client_cert: bool) -> TlsAcceptor {
            acceptor_and_cert(ask_for_client_cert).0
        }

        pub(super) fn acceptor_and_cert(ask_for_client_cert: bool) -> (TlsAcceptor, CertificateDer<'static>) {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
            let builder = rustls::ServerConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().unwrap();
            let builder = if ask_for_client_cert { builder.with_client_cert_verifier(Arc::new(AnyClient(provider))) } else { builder.with_no_client_auth() };
            let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));
            (TlsAcceptor::from(Arc::new(builder.with_single_cert(vec![cert.der().clone()], key).unwrap())), cert.der().clone())
        }

        /// Greets every TLS client that completes a handshake.
        fn greet(listener: TcpListener, acceptor: TlsAcceptor) {
            tokio::spawn(async move {
                loop {
                    let Ok((sock, _)) = listener.accept().await else { return };
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        if let Ok(mut tls) = acceptor.accept(sock).await {
                            let _ = tls.write_all(b":srv NOTICE * :hello\r\n").await;
                            let _ = tls.shutdown().await;
                        }
                    });
                }
            });
        }

        #[tokio::test]
        async fn a_pinned_certificate_is_trusted_without_a_chain_and_only_that_one() {
            let (listener, mut ep) = tls_listen().await;
            let (acceptor, cert) = acceptor_and_cert(false);
            greet(listener, acceptor);
            let fingerprint = crate::certs::fingerprints_of(&cert).sha256;

            // Unpinned, the refusal names the certificate so it can be trusted.
            let err = format!("{:#}", connect(&ep).await.err().expect("self-signed"));
            assert!(err.starts_with("TLS handshake failed"), "{err}");
            assert_eq!(offered_fingerprint(&err), Some(fingerprint.as_str()), "{err}");
            assert!(!err.contains("changed"), "{err}");

            // Pinned, typed the way such fingerprints are usually shown.
            let shown: Vec<String> = fingerprint.as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).to_uppercase()).collect();
            ep.pinned_cert = Some(shown.join(":"));
            let (mut reader, _writer) = connect(&ep).await.unwrap();
            assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":srv NOTICE * :hello"));

            // Another certificate is refused, even with verification off.
            ep.pinned_cert = Some("00".repeat(32));
            ep.accept_invalid_certs = true;
            let err = format!("{:#}", connect(&ep).await.err().expect("not the pinned certificate"));
            assert!(err.contains("the server's certificate changed"), "{err}");
            assert_eq!(offered_fingerprint(&err), Some(fingerprint.as_str()), "{err}");

            // A pin that is no fingerprint trusts nothing.
            ep.pinned_cert = Some("abc".into());
            let err = format!("{:#}", connect(&ep).await.err().expect("no usable pin"));
            assert!(err.contains("not a SHA-256 hash"), "{err}");
        }

        #[tokio::test]
        async fn roots_the_system_trusts_are_trusted_alongside_the_bundled_ones() {
            let (listener, ep) = tls_listen().await;
            let (acceptor, cert) = acceptor_and_cert(false);
            greet(listener, acceptor);
            let bundled = roots_with([]);
            assert_eq!(bundled.len(), webpki_roots::TLS_SERVER_ROOTS.len());
            assert!(connect_with(&ep, Some((Trust::Chain(Arc::new(bundled)), None))).await.is_err());
            // What cannot be parsed is skipped rather than failing every connection.
            let roots = roots_with([cert, CertificateDer::from(vec![1, 2, 3])]);
            assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len() + 1);
            let (mut reader, _writer) = connect_with(&ep, Some((Trust::Chain(Arc::new(roots)), None))).await.unwrap();
            assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":srv NOTICE * :hello"));
        }

        #[tokio::test]
        async fn tls_runs_through_a_socks5_proxy_to_a_name_only_the_proxy_can_resolve() {
            let (proxy, mut ep) = tls_listen().await;
            let (acceptor, cert) = acceptor_and_cert(false);
            ep.proxy = Some(ProxyConfig { kind: ProxyKind::Socks5, host: "127.0.0.1".into(), port: ep.port, ..Default::default() });
            ep.host = "hearthexamplehiddenservice.onion".into();
            ep.port = 6697;
            ep.pinned_cert = Some(crate::certs::fingerprints_of(&cert).sha256);
            let server = tokio::spawn(async move {
                let (sock, target, _) = proxy::socks5_accept(&proxy, 0).await;
                let mut tls = acceptor.accept(sock).await.unwrap();
                tls.write_all(b":srv NOTICE * :hello\r\n").await.unwrap();
                tls.shutdown().await.unwrap();
                target
            });
            let (mut reader, _writer) = connect(&ep).await.unwrap();
            assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":srv NOTICE * :hello"));
            assert_eq!(server.await.unwrap(), "hearthexamplehiddenservice.onion:6697");
        }

        async fn tls_listen() -> (TcpListener, Endpoint) {
            let (listener, mut ep) = listen().await;
            ep.tls = true;
            (listener, ep)
        }

        #[tokio::test]
        async fn accept_invalid_certs_controls_certificate_verification() {
            let (listener, mut ep) = tls_listen().await;
            greet(listener, acceptor(false));
            let err = connect(&ep).await.err().expect("a self-signed certificate is not trusted");
            assert!(format!("{err:#}").contains("TLS handshake failed"), "{err:#}");
            ep.accept_invalid_certs = true;
            let (mut reader, _writer) = connect(&ep).await.unwrap();
            assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":srv NOTICE * :hello"));
        }

        #[tokio::test]
        async fn a_client_certificate_is_presented() {
            let dir = crate::test_util::TempDir::new();
            let made = crate::certs::generate(dir.path(), "me").unwrap();
            let (listener, mut ep) = tls_listen().await;
            ep.accept_invalid_certs = true;
            ep.client_cert = Some(made.path.clone());
            let acceptor = acceptor(true);
            let server = tokio::spawn(async move {
                let (sock, _) = listener.accept().await.unwrap();
                let tls = acceptor.accept(sock).await.unwrap();
                let peer = tls.get_ref().1.peer_certificates().map(|c| c.to_vec());
                peer.and_then(|c| c.first().map(|der| crate::certs::fingerprints_of(der).sha256))
            });
            let (_reader, _writer) = connect(&ep).await.unwrap();
            assert_eq!(server.await.unwrap(), Some(made.sha256));
        }

        #[tokio::test]
        async fn a_missing_client_certificate_file_fails_before_connecting() {
            let (listener, mut ep) = tls_listen().await;
            ep.client_cert = Some("/nonexistent/hearth-cert.pem".into());
            let err = connect(&ep).await.err().expect("no such file");
            assert!(format!("{err:#}").contains("could not read client certificate"), "{err:#}");
            assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err(), "nothing connected");
        }
    }

    pub(super) mod proxy {
        use super::*;

        /// Play a SOCKS5 proxy for one connection, answering the request with
        /// `reply` (0 grants it). The target is `host:port`, where a host that
        /// arrived as an address rather than a name is marked `ip:`.
        pub async fn socks5_accept(listener: &TcpListener, reply: u8) -> (TcpStream, String, Option<(String, String)>) {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut head = [0u8; 2];
            sock.read_exact(&mut head).await.unwrap();
            assert_eq!(head[0], 5);
            let mut methods = vec![0u8; head[1] as usize];
            sock.read_exact(&mut methods).await.unwrap();
            let login = if methods.contains(&2) {
                sock.write_all(&[5, 2]).await.unwrap();
                assert_eq!(sock.read_u8().await.unwrap(), 1);
                let mut read = async || {
                    let mut text = vec![0u8; sock.read_u8().await.unwrap() as usize];
                    sock.read_exact(&mut text).await.unwrap();
                    String::from_utf8(text).unwrap()
                };
                let login = (read().await, read().await);
                let ok = login.1 != "wrong";
                sock.write_all(&[1, if ok { 0 } else { 1 }]).await.unwrap();
                Some(login)
            } else {
                sock.write_all(&[5, 0]).await.unwrap();
                None
            };
            let mut request = [0u8; 4];
            if sock.read_exact(&mut request).await.is_err() {
                return (sock, String::new(), login);
            }
            assert_eq!(request[..3], [5, 1, 0]);
            let host = match request[3] {
                3 => {
                    let mut name = vec![0u8; sock.read_u8().await.unwrap() as usize];
                    sock.read_exact(&mut name).await.unwrap();
                    String::from_utf8(name).unwrap()
                }
                1 => {
                    let mut ip = [0u8; 4];
                    sock.read_exact(&mut ip).await.unwrap();
                    format!("ip:{}", std::net::Ipv4Addr::from(ip))
                }
                other => panic!("address type {other}"),
            };
            let port = sock.read_u16().await.unwrap();
            // Answer with a bound name, the longest form there is to skip.
            sock.write_all(&[5, reply, 0, 3, 5, b'b', b'o', b'u', b'n', b'd', 0, 0]).await.unwrap();
            (sock, format!("{host}:{port}"), login)
        }

        fn via(kind: ProxyKind, listener: &TcpListener, ep: &mut Endpoint) {
            ep.proxy = Some(ProxyConfig { kind, host: "127.0.0.1".into(), port: listener.local_addr().unwrap().port(), ..Default::default() });
        }

        #[tokio::test]
        async fn socks5_sends_the_name_unresolved_and_logs_in_when_asked() {
            let (listener, mut ep) = listen().await;
            via(ProxyKind::Socks5, &listener, &mut ep);
            ep.host = "irc.hearth.invalid".into();
            ep.port = 6667;
            let server = tokio::spawn(async move {
                let (mut sock, target, login) = socks5_accept(&listener, 0).await;
                sock.write_all(b"PING a\r\n").await.unwrap();
                let (mut again, literal, with_login) = socks5_accept(&listener, 0).await;
                again.write_all(b"PING b\r\n").await.unwrap();
                (target, login, literal, with_login)
            });
            let (mut reader, _writer) = connect(&ep).await.unwrap();
            assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PING a"));

            ep.host = "192.0.2.7".into();
            let proxy = ep.proxy.as_mut().unwrap();
            (proxy.username, proxy.password) = ("ember".into(), "s3cret".into());
            let (mut reader, _writer) = connect(&ep).await.unwrap();
            assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PING b"));

            let (target, login, literal, with_login) = server.await.unwrap();
            assert_eq!((target.as_str(), login), ("irc.hearth.invalid:6667", None));
            assert_eq!((literal.as_str(), with_login), ("ip:192.0.2.7:6667", Some(("ember".to_string(), "s3cret".to_string()))));
        }

        #[tokio::test]
        async fn socks5_failures_say_what_went_wrong() {
            let (listener, mut ep) = listen().await;
            via(ProxyKind::Socks5, &listener, &mut ep);
            ep.host = "irc.hearth.invalid".into();
            ep.proxy.as_mut().unwrap().password = "wrong".into();
            let server = tokio::spawn(async move {
                socks5_accept(&listener, 0).await;
                socks5_accept(&listener, 5).await;
                let (mut sock, _) = listener.accept().await.unwrap();
                // Read the greeting and stay until the client hangs up: closing with unread bytes
                // resets the link on Windows, and the reset can beat the reply to the client.
                let mut greeting = [0u8; 3];
                sock.read_exact(&mut greeting).await.unwrap();
                sock.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await.unwrap();
                let _ = sock.read_to_end(&mut Vec::new()).await;
            });
            let err = format!("{:#}", connect(&ep).await.err().unwrap());
            assert_eq!(err, "proxy: the username or password was rejected");
            assert!(!err.contains("wrong"));
            ep.proxy.as_mut().unwrap().password.clear();
            let err = format!("{:#}", connect(&ep).await.err().unwrap());
            assert_eq!(err, format!("proxy: could not reach irc.hearth.invalid:{} (connection refused)", ep.port));
            let err = format!("{:#}", connect(&ep).await.err().unwrap());
            assert_eq!(err, "proxy: not a SOCKS5 proxy");
            server.await.unwrap();
            // And a proxy that is not there is named as the proxy.
            let err = format!("{:#}", connect(&ep).await.err().unwrap());
            assert!(err.starts_with("connecting to the proxy: could not reach 127.0.0.1:"), "{err}");
        }

        /// Play an HTTP proxy for one connection: the request head, answered with `status`.
        async fn http_accept(listener: &TcpListener, status: &str) -> (TcpStream, String) {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(sock.read_u8().await.unwrap());
            }
            sock.write_all(format!("HTTP/1.1 {status}\r\nProxy-Agent: test\r\n\r\n").as_bytes()).await.unwrap();
            (sock, String::from_utf8(head).unwrap())
        }

        #[tokio::test]
        async fn a_websocket_runs_through_an_http_connect_proxy() {
            let (listener, mut ep) = listen().await;
            via(ProxyKind::Http, &listener, &mut ep);
            ep.host = "irc.hearth.invalid".into();
            ep.port = 8080;
            ep.websocket_path = Some("/irc".into());
            let proxy = ep.proxy.as_mut().unwrap();
            (proxy.username, proxy.password) = ("ember".into(), "s3cret".into());
            let server = tokio::spawn(async move {
                let (sock, head) = http_accept(&listener, "200 Connection established").await;
                #[allow(clippy::result_large_err)]
                let pick = |_: &Request, mut resp: Response| {
                    resp.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static("text.ircv3.net"));
                    Ok(resp)
                };
                let mut ws = tokio_tungstenite::accept_hdr_async(sock, pick).await.unwrap();
                ws.send(WsMessage::text("PING a")).await.unwrap();
                let (_, refused) = http_accept(&listener, "403 Forbidden").await;
                let (_, unauthorized) = http_accept(&listener, "407 Proxy Authentication Required").await;
                (head, refused, unauthorized)
            });
            let (mut reader, _writer) = connect(&ep).await.unwrap();
            assert_eq!(reader.next_line().await.unwrap().as_deref(), Some("PING a"));

            ep.proxy.as_mut().unwrap().username.clear();
            ep.proxy.as_mut().unwrap().password.clear();
            ep.host = "2001:db8::1".into();
            let err = format!("{:#}", connect(&ep).await.err().unwrap());
            assert_eq!(err, "proxy: could not reach [2001:db8::1]:8080 (HTTP/1.1 403 Forbidden)");
            let err = format!("{:#}", connect(&ep).await.err().unwrap());
            assert_eq!(err, "proxy: the username or password was rejected");

            let (head, refused, _) = server.await.unwrap();
            // "ember:s3cret"
            assert_eq!(
                head,
                "CONNECT irc.hearth.invalid:8080 HTTP/1.1\r\nHost: irc.hearth.invalid:8080\r\nProxy-Authorization: Basic ZW1iZXI6czNjcmV0\r\n\r\n"
            );
            assert_eq!(refused, "CONNECT [2001:db8::1]:8080 HTTP/1.1\r\nHost: [2001:db8::1]:8080\r\n\r\n");
        }
    }

    #[tokio::test]
    async fn lines_that_are_not_utf8_are_read_in_the_servers_fallback_encoding() {
        let (listener, mut ep) = listen().await;
        let server = crate::config::ServerConfig { fallback_encoding: "Windows-1251".into(), ..Default::default() };
        ep.fallback = Endpoint::for_server(&server, false, 6667).fallback;
        let (client, peer) = tokio::join!(connect(&ep), listener.accept());
        let (mut reader, _writer) = client.unwrap();
        let (mut sock, _) = peer.unwrap();
        sock.write_all(b":x PRIVMSG #a :\xcf\xf0\xe8\xe2\xe5\xf2\r\n:x PRIVMSG #a :\xd0\x9f\xd1\x80\xd0\xb8\r\n").await.unwrap();
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":x PRIVMSG #a :Привет"));
        // UTF-8 is still read as UTF-8.
        assert_eq!(reader.next_line().await.unwrap().as_deref(), Some(":x PRIVMSG #a :При"));
    }

    #[test]
    fn fallback_encodings_are_named_by_label() {
        let of = |label: &str| Fallback::for_label(label).unwrap();
        assert_eq!(of("windows-1252").decode(b"\x80 caf\xe9"), "€ café");
        assert_eq!(of("koi8-r").decode(b"\xf0\xd2\xc9"), "При");
        assert_eq!(of(" Shift_JIS ").decode(b"\x82\xb1\x82\xf1"), "こん");
        // Latin-1 by name is the byte-for-code-point reading, not windows-1252.
        for latin1 in ["", "ISO-8859-1", "latin1"] {
            assert_eq!(of(latin1), Fallback::default(), "{latin1}");
            assert_eq!(of(latin1).decode(b"\x80\xe9"), "\u{80}é");
        }
        // Unknown, or not a superset of ASCII, which line splitting relies on.
        assert_eq!(Fallback::for_label("klingon"), None);
        assert_eq!(Fallback::for_label("utf-16le"), None);
        // An unusable label in a config falls back to the default rather than failing the connection.
        let server = crate::config::ServerConfig { fallback_encoding: "klingon".into(), ..Default::default() };
        assert_eq!(Endpoint::for_server(&server, true, 6697).fallback, Fallback::default());
    }

    #[test]
    fn decode_prefers_utf8() {
        let latin1 = Fallback::default();
        assert_eq!(latin1.decode("naïve ☃".as_bytes()), "naïve ☃");
        assert_eq!(latin1.decode(b"\xa3\xff"), "£ÿ");
    }
}
