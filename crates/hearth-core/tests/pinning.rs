//! Trusting one certificate by its fingerprint, for self-signed servers and
//! personal bouncers.

mod common;

use common::*;
use hearth_core::irc::events::{Event, Status};
use hearth_core::irc::transport::offered_fingerprint;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::TlsAcceptor;

/// A TLS server with a fresh self-signed certificate, and that certificate's fingerprint.
fn self_signed() -> (TlsAcceptor, String) {
    let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .unwrap();
    let fingerprint = Sha256::digest(cert.der()).iter().map(|b| format!("{b:02x}")).collect();
    (TlsAcceptor::from(Arc::new(config)), fingerprint)
}

/// The error of the first failed connection attempt.
async fn first_error(h: &Harness) -> String {
    match wait_event(&h.events, "a failed connection", |e| matches!(e, Event::Status { status: Status::Disconnected, error: Some(_), .. })).await {
        Event::Status { error: Some(e), .. } => e,
        _ => unreachable!(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unverified_certificate_is_refused_with_its_fingerprint_and_a_changed_one_is_not_repinned() {
    let h = Harness::new().await;
    let (acceptor, fingerprint) = self_signed();
    let mut server = h.server();
    server.tls = true;
    h.mgr.connect(&server);
    let (sock, _) = must("the client", h.listener.accept()).await.unwrap();
    assert!(acceptor.accept(sock).await.is_err(), "the client gives up on the handshake");
    let error = first_error(&h).await;
    assert_eq!(offered_fingerprint(&error), Some(fingerprint.as_str()), "{error}");
    h.mgr.disconnect_all();

    // Pinned to what the server used to present: the new certificate is an error, every time.
    let h = Harness::new().await;
    server = h.server();
    server.tls = true;
    server.pinned_cert_sha256 = "11".repeat(32);
    h.mgr.connect(&server);
    let (sock, _) = must("the client", h.listener.accept()).await.unwrap();
    assert!(acceptor.accept(sock).await.is_err());
    let error = first_error(&h).await;
    assert!(error.contains("the server's certificate changed"), "{error}");
    assert_eq!(offered_fingerprint(&error), Some(fingerprint.as_str()), "{error}");
    // The retry is refused too: nothing was learned from the first attempt.
    h.mgr.reconnect(&server.id);
    let (sock, _) = must("the retry", h.listener.accept()).await.unwrap();
    assert!(acceptor.accept(sock).await.is_err());
    h.mgr.disconnect_all();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_connection_registers_and_may_persist_an_sts_policy() {
    let h = Harness::new().await;
    let (acceptor, fingerprint) = self_signed();
    let mut server = h.server();
    server.tls = true;
    server.pinned_cert_sha256 = fingerprint;
    // Left on from before the pin existed; the pin is what verifies the link now.
    server.accept_invalid_certs = true;
    h.mgr.connect(&server);

    let (sock, _) = must("the client", h.listener.accept()).await.unwrap();
    let mut tls = BufReader::new(must("the handshake", acceptor.accept(sock)).await.unwrap());
    let mut line = String::new();
    must("CAP LS", tls.read_line(&mut line)).await.unwrap();
    assert_eq!(line.trim_end(), "CAP LS 302");
    tls.get_mut().write_all(format!(":srv CAP * LS :sts=duration=300,port={}\r\n", server.port).as_bytes()).await.unwrap();
    must("the policy to be stored", async {
        while h.db.sts_policy("127.0.0.1").is_none() {
            real_sleep(ms(5)).await;
        }
    })
    .await;
    assert_eq!(h.db.sts_policy("127.0.0.1").unwrap().port, server.port);
    h.mgr.disconnect_all();
}
