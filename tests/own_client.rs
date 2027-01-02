//! Requests of the browser itself with a secret of the user, to a pretend server.

use std::sync::{Arc, LazyLock, Mutex};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use http::HeaderMap;
use net::async_runtime::{init_async_runtime, spawn_blocking_task};
use net::connector::{
    CACertificates, CertificateErrorOverrideManager, TlsConfig, create_tls_config,
};
use net::own_client::{Message, Part, Problem, exchange, send};
use net::proxy::{Kind, Route, Server, direct};
use net_traits::AsyncRuntime;

static RUNTIME: LazyLock<Mutex<Box<dyn AsyncRuntime>>> =
    LazyLock::new(|| Mutex::new(init_async_runtime()));

fn tls(ignores_errors: bool) -> Arc<TlsConfig> {
    let manager = CertificateErrorOverrideManager::new();
    Arc::new(create_tls_config(
        CACertificates::Default,
        ignores_errors,
        manager,
    ))
}

/// Takes one connection, sends the answer and returns what it got. With a tunnel, the client has
/// to ask for one first.
async fn serve(listener: TcpListener, has_tunnel: bool, answer: &'static [u8]) -> String {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut got = Vec::new();
    if has_tunnel {
        while !got.ends_with(b"\r\n\r\n") {
            got.push(stream.read_u8().await.unwrap());
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
    }
    let certificate =
        include_bytes!("../engine/servo-net/tests/self_signed_certificate_for_testing.crt");
    let key = include_bytes!("../engine/servo-net/tests/privatekey_for_testing.key");
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(certificate).unwrap()],
            PrivateKeyDer::from_pem_slice(key).unwrap(),
        )
        .unwrap();
    let Ok(mut stream) = TlsAcceptor::from(Arc::new(config)).accept(stream).await else {
        return "no handshake".into();
    };
    let mut buffer = [0; 4096];
    while !got.ends_with(b"{}") {
        match stream.read(&mut buffer).await {
            Ok(count @ 1..) => got.extend_from_slice(&buffer[..count]),
            _ => break,
        }
    }
    stream.write_all(answer).await.unwrap();
    let _ = stream.shutdown().await;
    String::from_utf8(got).unwrap()
}

/// The result, the parts as text, and what the server got.
fn ask(
    answer: &'static [u8],
    is_trusting: bool,
    through_proxy: bool,
) -> (Result<(), Problem>, Vec<String>, String) {
    drop(RUNTIME.lock().unwrap());
    spawn_blocking_task(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes = match through_proxy {
            true => Arc::new([Route::Through(Server {
                kind: Kind::Http,
                host: "127.0.0.1".into(),
                port,
            })]),
            false => direct(),
        };
        let server = tokio::spawn(serve(listener, through_proxy, answer));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "made-up".parse().unwrap());
        let message = Message {
            host: "localhost",
            path: "/v1/x".into(),
            headers,
            body: Some(b"{}".to_vec()),
        };
        let mut parts = Vec::new();
        let mut on_part = |part| {
            parts.push(match part {
                Part::Status(status) => status.to_string(),
                Part::Bytes(bytes) => String::from_utf8(bytes.to_vec()).unwrap(),
                Part::End(_) => unreachable!("only `send` says so"),
            });
        };
        let routes = async { Ok(routes) };
        let result = exchange(message, port, tls(is_trusting), routes, &mut on_part).await;
        (result, parts, server.await.unwrap())
    })
}

#[test]
fn answers_come_in_parts() {
    let answer =
        b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
    let (result, parts, got) = ask(answer, true, false);
    assert_eq!(result, Ok(()));
    assert_eq!(
        (parts[0].as_str(), parts[1..].concat().as_str()),
        ("200", "abcde")
    );
    let got = got.to_ascii_lowercase();
    assert!(got.starts_with("post /v1/x http/1.1\r\n"), "{got}");
    for line in ["x-api-key: made-up", "host: localhost", "content-length: 2"] {
        assert!(got.contains(&format!("\r\n{line}\r\n")), "{got}");
    }
    assert!(!got.contains("cookie") && !got.contains("referer"), "{got}");
}

#[test]
fn a_wrong_certificate_gets_nothing() {
    let (result, parts, got) = ask(b"", false, false);
    assert_eq!((result, parts.len()), (Err(Problem::Unreachable), 0));
    assert_eq!(got, "no handshake");
}

#[test]
fn redirects_lead_nowhere() {
    let answer = b"HTTP/1.1 302 Found\r\nlocation: https://a.example/\r\ncontent-length: 0\r\n\r\n";
    let (result, parts, _) = ask(answer, true, false);
    assert_eq!((result, parts), (Ok(()), vec!["302".to_owned()]));
}

#[test]
fn a_cut_off_answer_is_none() {
    let (result, parts, _) = ask(
        b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nabc",
        true,
        false,
    );
    assert_eq!((result, parts[0].as_str()), (Err(Problem::Broken), "200"));
}

#[test]
fn a_proxy_is_only_a_tunnel() {
    let (result, _, got) = ask(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n", true, true);
    assert_eq!(result, Ok(()));
    let (tunnel, _) = got.split_once("\r\n\r\n").unwrap();
    assert!(tunnel.starts_with("CONNECT localhost:"), "{got}");
    assert!(!tunnel.contains("made-up"), "{got}");
}

#[test]
fn nothing_is_sent_before_certificates_are_known() {
    drop(RUNTIME.lock().unwrap());
    let (sender, receiver) = std::sync::mpsc::channel();
    let message = Message {
        host: "localhost",
        path: "/".into(),
        headers: HeaderMap::new(),
        body: None,
    };
    let exchange = send(message, async { Ok(direct()) }, move |part| {
        if let Part::End(result) = part {
            sender.send(result).unwrap();
        }
    });
    assert_eq!(receiver.recv().unwrap(), Err(Problem::Unsafe));
    drop(exchange);
}
