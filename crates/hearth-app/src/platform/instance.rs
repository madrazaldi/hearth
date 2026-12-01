//! One running Hearth per data directory. Two engines on one database would
//! fight over the log and connect every network twice, so the first launch
//! holds a lock in the data directory and listens on a local socket; a later
//! launch hands it its `irc://` links (or just "show yourself") and exits.
//!
//! Unix uses a socket file next to the lock. Windows has no Unix sockets in
//! std, so there the first instance listens on loopback TCP and writes the port
//! and a random token to a file only this user can read; a message without the
//! token is ignored.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
#[cfg(any(unix, test))]
use std::path::PathBuf;
use std::time::{Duration, Instant};

const LOCK: &str = "instance.lock";
#[cfg(unix)]
const SOCKET: &str = "instance.sock";
#[cfg(not(unix))]
const PORT_FILE: &str = "instance.port";

/// The most a second launch may send, so a stray client cannot make the first one buffer forever.
const MAX_MESSAGE: u64 = 16 * 1024;
/// How long a second launch keeps trying while the first one is still starting.
const CONNECT_FOR: Duration = Duration::from_secs(3);

/// What a second launch asks of the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Show,
    Open(String),
}

pub enum Claim {
    /// This process is the one. Keep the value alive: it holds the lock.
    Primary(Primary),
    /// Another instance is running and has been told; this process should exit.
    Forwarded,
    /// Another instance holds the lock but did not answer (hung, or still starting after
    /// several seconds). Starting a second engine on its database would be worse than not starting.
    Unreachable(io::Error),
}

pub struct Primary {
    _lock: File,
    listener: Listener,
    #[cfg(unix)]
    socket: PathBuf,
}

/// Claims `dir` for this process, or hands `requests` to the process that has it.
pub fn claim(dir: &Path, requests: &[Request]) -> io::Result<Claim> {
    std::fs::create_dir_all(dir)?;
    let lock = File::options().create(true).truncate(false).write(true).open(dir.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => Ok(Claim::Primary(Primary::listen(lock, dir)?)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(match forward(dir, requests) {
            Ok(()) => Claim::Forwarded,
            Err(e) => Claim::Unreachable(e),
        }),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

impl Primary {
    /// Delivers each request from later launches to `on_request`, on a thread of its own.
    pub fn serve(self, on_request: impl Fn(Request) + Send + 'static) {
        let spawned = std::thread::Builder::new().name("hearth-instance".into()).spawn(move || {
            let this = self;
            loop {
                match this.listener.accept() {
                    Ok(stream) => {
                        for request in this.read(stream) {
                            on_request(request);
                        }
                    }
                    // A client that gave up mid-connect; keep listening, without spinning.
                    Err(e) => {
                        log::warn!("another launch could not reach this one: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("could not listen for other launches: {e}");
        }
    }

    fn read(&self, stream: impl Read) -> Vec<Request> {
        let mut lines = BufReader::new(stream.take(MAX_MESSAGE)).lines();
        if !self.listener.authorized(lines.next().and_then(Result::ok).as_deref()) {
            return Vec::new();
        }
        lines.map_while(Result::ok).filter_map(|l| decode(&l)).collect()
    }
}

#[cfg(unix)]
impl Drop for Primary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn forward(dir: &Path, requests: &[Request]) -> io::Result<()> {
    let deadline = Instant::now() + CONNECT_FOR;
    let (mut stream, token) = loop {
        match connect(dir) {
            Ok(found) => break found,
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    stream.write_all(encode_with(&token, requests).as_bytes())?;
    stream.flush()
}

/// The token line first, then one request per line. A launch with nothing to open asks to be shown.
fn encode_with(token: &str, requests: &[Request]) -> String {
    let mut out = format!("{token}\n");
    if requests.is_empty() {
        out.push_str("show\n");
    }
    for r in requests {
        match r {
            Request::Show => out.push_str("show\n"),
            Request::Open(url) => out.push_str(&format!("open {url}\n")),
        }
    }
    out
}

fn decode(line: &str) -> Option<Request> {
    match line.trim_end_matches('\r') {
        "show" => Some(Request::Show),
        l => {
            let url = l.strip_prefix("open ")?;
            hearth_model::irc_url::is_irc_url(url).then(|| Request::Open(url.to_string()))
        }
    }
}

/// The launch arguments Hearth handles: `irc://` and `ircs://` links.
pub fn requests_from_args(args: impl IntoIterator<Item = String>) -> Vec<Request> {
    args.into_iter().filter(|a| hearth_model::irc_url::is_irc_url(a)).map(Request::Open).collect()
}

// ── Unix: a socket file ──────────────────────────────────────

#[cfg(unix)]
struct Listener(std::os::unix::net::UnixListener);

#[cfg(unix)]
impl Primary {
    fn listen(lock: File, dir: &Path) -> io::Result<Primary> {
        let socket = dir.join(SOCKET);
        // Holding the lock means any socket file left here belongs to a process that is gone.
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        Ok(Primary { _lock: lock, listener: Listener(listener), socket })
    }
}

#[cfg(unix)]
impl Listener {
    fn accept(&self) -> io::Result<std::os::unix::net::UnixStream> {
        let (stream, _) = self.0.accept()?;
        // macOS refuses this (EINVAL) once the client has already closed, which is harmless.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        Ok(stream)
    }

    /// The socket file sits in the user's data directory; reaching it is the authorization.
    fn authorized(&self, token: Option<&str>) -> bool {
        token.is_some()
    }
}

#[cfg(unix)]
fn connect(dir: &Path) -> io::Result<(std::os::unix::net::UnixStream, String)> {
    Ok((std::os::unix::net::UnixStream::connect(dir.join(SOCKET))?, "hearth".into()))
}

// ── Windows: loopback TCP with a token ───────────────────────

#[cfg(not(unix))]
struct Listener {
    listener: std::net::TcpListener,
    token: String,
}

#[cfg(not(unix))]
impl Primary {
    fn listen(lock: File, dir: &Path) -> io::Result<Primary> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let token = random_token();
        std::fs::write(dir.join(PORT_FILE), format!("{} {token}", listener.local_addr()?.port()))?;
        Ok(Primary { _lock: lock, listener: Listener { listener, token } })
    }
}

#[cfg(not(unix))]
impl Listener {
    fn accept(&self) -> io::Result<std::net::TcpStream> {
        let (stream, _) = self.listener.accept()?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        Ok(stream)
    }

    fn authorized(&self, token: Option<&str>) -> bool {
        token == Some(self.token.as_str())
    }
}

#[cfg(not(unix))]
fn port_file(dir: &Path) -> io::Result<(u16, String)> {
    let text = std::fs::read_to_string(dir.join(PORT_FILE))?;
    let (port, token) = text.trim().split_once(' ').ok_or_else(|| io::Error::other("bad instance file"))?;
    Ok((port.parse().map_err(io::Error::other)?, token.to_string()))
}

#[cfg(not(unix))]
fn connect(dir: &Path) -> io::Result<(std::net::TcpStream, String)> {
    let (port, token) = port_file(dir)?;
    Ok((std::net::TcpStream::connect(("127.0.0.1", port))?, token))
}

#[cfg(not(unix))]
fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    // RandomState is seeded from the OS's random source.
    (0..2)
        .map(|i| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            format!("{:016x}", h.finish())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hearth-instance-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn requests_round_trip_and_only_irc_links_are_taken() {
        let requests = [Request::Show, Request::Open("ircs://irc.example.org/rust".into())];
        let text = encode_with("t", &requests);
        let decoded: Vec<_> = text.lines().skip(1).filter_map(decode).collect();
        assert_eq!(decoded, requests);
        assert_eq!(encode_with("t", &[]), "t\nshow\n");
        assert_eq!(decode("open https://example.com"), None);
        assert_eq!(decode("open file:///etc/passwd"), None);
        assert_eq!(decode("rm -rf"), None);
        let args = ["hearth", "--mock", "irc://h/a", "https://x", "IRCS://h/b"].map(String::from);
        assert_eq!(requests_from_args(args), vec![Request::Open("irc://h/a".into()), Request::Open("IRCS://h/b".into())]);
    }

    #[test]
    fn a_second_claim_forwards_to_the_first() {
        let dir = temp_dir();
        let Claim::Primary(primary) = claim(&dir, &[]).unwrap() else { panic!("the first claim should win") };
        let (tx, rx) = mpsc::channel();
        primary.serve(move |r| drop(tx.send(r)));

        let link = Request::Open("irc://irc.example.org/rust".into());
        assert!(matches!(claim(&dir, std::slice::from_ref(&link)).unwrap(), Claim::Forwarded));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), link);
        assert!(matches!(claim(&dir, &[]).unwrap(), Claim::Forwarded));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Request::Show);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lock_left_by_a_finished_process_is_taken_over() {
        let dir = temp_dir().with_extension("stale");
        let _ = std::fs::remove_dir_all(&dir);
        let Claim::Primary(primary) = claim(&dir, &[]).unwrap() else { panic!("nobody else holds it") };
        drop(primary);
        assert!(matches!(claim(&dir, &[]).unwrap(), Claim::Primary(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
