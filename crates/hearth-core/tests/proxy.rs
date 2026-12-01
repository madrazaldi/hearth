//! A server reached through a proxy stays behind it: for the first
//! connection, for an STS upgrade and for every reconnect.

mod common;

use common::*;
use hearth_core::config::{ProxyConfig, ProxyKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Play a SOCKS5 proxy for the next connection: grant the request and return
/// the stream with the `name:port` it asked for.
async fn socks5(listener: &TcpListener) -> (TcpStream, String) {
    must("a connection to the proxy", async {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut hello = [0u8; 3];
        sock.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello, [5, 1, 0]);
        sock.write_all(&[5, 0]).await.unwrap();
        let mut request = [0u8; 5];
        sock.read_exact(&mut request).await.unwrap();
        assert_eq!(request[..4], [5, 1, 0, 3], "the name is sent for the proxy to resolve");
        let mut name = vec![0u8; request[4] as usize];
        sock.read_exact(&mut name).await.unwrap();
        let port = sock.read_u16().await.unwrap();
        sock.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        (sock, format!("{}:{port}", String::from_utf8(name).unwrap()))
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_sts_upgrade_and_the_reconnects_after_it_stay_behind_the_proxy() {
    let h = Harness::new().await;
    let mut server = h.server();
    // Nothing answers to this name or listens on these ports: only the proxy can get there.
    server.host = "irc.hearth.invalid".into();
    server.port = 6667;
    server.proxy = ProxyConfig { kind: ProxyKind::Socks5, host: "127.0.0.1".into(), port: h.listener.local_addr().unwrap().port(), ..Default::default() };
    h.mgr.connect(&server);

    let (sock, target) = socks5(&h.listener).await;
    assert_eq!(target, "irc.hearth.invalid:6667");
    let mut p = Peer::over(sock);
    p.expect("CAP LS").await;
    p.send(":srv CAP * LS :sts=port=6697,duration=300").await;

    // The upgrade to TLS asks the proxy for the new port.
    let (mut sock, target) = socks5(&h.listener).await;
    assert_eq!(target, "irc.hearth.invalid:6697");
    assert_eq!(must("the TLS hello", sock.read_u8()).await.unwrap(), 0x16);
    drop(sock);

    // So does the retry after that link fails.
    let (mut sock, target) = socks5(&h.listener).await;
    assert_eq!(target, "irc.hearth.invalid:6697");
    assert_eq!(must("the TLS hello", sock.read_u8()).await.unwrap(), 0x16);
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn registration_runs_over_the_proxied_link() {
    let h = Harness::new().await;
    let mut server = h.server();
    server.host = "irc.hearth.invalid".into();
    server.proxy = ProxyConfig { kind: ProxyKind::Socks5, host: "127.0.0.1".into(), port: server.port, ..Default::default() };
    h.mgr.connect(&server);
    let mut p = Peer::over(socks5(&h.listener).await.0);
    p.register("server-time").await;
    p.send(":alice!u@h PRIVMSG me :hello").await;
    assert_eq!(h.event(|m| m.command == "PRIVMSG").await.params[1], "hello");
    h.mgr.disconnect_all();
}
