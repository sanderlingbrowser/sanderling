//! Connections through the real relay, with real sockets and a TURN server on this computer.

#[path = "../tests/common/mod.rs"]
mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use common::{Pair, Side, opus};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::relay::{FromRelay, Options, Page, Relay, ToRelay};
use crate::stun::{BINDING, Class, Message, Writer};
use crate::turn::on_channel;
use crate::turn::tests::Server;
use crate::*;

const SOON: Duration = Duration::from_secs(5);

fn page(relay: &Relay) -> (Page, mpsc::Receiver<FromRelay>) {
    let (sender, events) = mpsc::channel();
    (relay.page(move |event| _ = sender.send(event)), events)
}

fn bound(events: &mpsc::Receiver<FromRelay>) -> (u16, Option<std::net::IpAddr>, Option<String>) {
    match events.recv_timeout(SOON).unwrap() {
        FromRelay::Bound { port, ip, name, .. } => (port, ip, name),
        other => panic!("{other:?}"),
    }
}

fn question() -> Vec<u8> {
    Writer::new(Class::Request, BINDING).finish()
}

fn calls(relay: &Relay, visible: bool) -> Calls {
    Calls::start(|inbox| {
        let page = relay.page(move |event| inbox.received(event));
        page.show_addresses(visible);
        page
    })
    .unwrap()
}

#[test]
fn pages_do_not_reach_other_programs_here() {
    let other = UdpSocket::bind("127.0.0.1:0").unwrap();
    other
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let to = other.local_addr().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut buffer = [0; 100];

    let relay = Relay::start(Options::default()).unwrap();
    let (page, events) = page(&relay);
    page.send(ToRelay::Bind {
        socket: 1,
        v6: false,
    });
    bound(&events);
    page.send(ToRelay::Send {
        socket: 1,
        to,
        data: question(),
    });
    assert!(other.recv(&mut buffer).is_err());
    page.send(ToRelay::Connect {
        socket: 2,
        to: listener.local_addr().unwrap(),
        tls: None,
    });
    assert!(matches!(
        events.recv_timeout(SOON),
        Ok(FromRelay::Gone { socket: 2 })
    ));

    // In a test it may, but still has to ask first.
    let relay = Relay::start(Options {
        loopback_for_tests: true,
        ..Options::default()
    })
    .unwrap();
    let (page, events) = self::page(&relay);
    page.send(ToRelay::Bind {
        socket: 1,
        v6: false,
    });
    bound(&events);
    page.send(ToRelay::Send {
        socket: 1,
        to,
        data: b"hello".to_vec(),
    });
    assert!(other.recv(&mut buffer).is_err());
    let question = question();
    page.send(ToRelay::Send {
        socket: 1,
        to,
        data: question.clone(),
    });
    let (length, from) = other.recv_from(&mut buffer).unwrap();
    assert_eq!(buffer[..length], question);
    other.send_to(b"not an answer", from).unwrap();
    let id = Message::parse(&question).unwrap().id;
    other
        .send_to(&Writer::with_id(Class::Success, BINDING, id).finish(), from)
        .unwrap();
    match events.recv_timeout(SOON).unwrap() {
        FromRelay::Received {
            socket: 1,
            from,
            data,
        } => {
            assert_eq!((from, Message::parse(&data).unwrap().id), (to, id));
        }
        other => panic!("{other:?}"),
    }
    page.send(ToRelay::Send {
        socket: 1,
        to,
        data: b"hello".to_vec(),
    });
    let length = other.recv(&mut buffer).unwrap();
    assert_eq!(&buffer[..length], b"hello");

    // Nothing is left of a page that has ended.
    drop(page);
    drop(relay);
    thread::sleep(Duration::from_millis(100));
    assert!(UdpSocket::bind(("0.0.0.0", from.port())).is_ok());
}

#[test]
fn pages_cannot_take_everything() {
    let relay = Relay::start(Options {
        loopback_for_tests: true,
        ..Options::default()
    })
    .unwrap();
    let (greedy, events) = page(&relay);
    for socket in 0..400 {
        greedy.send(ToRelay::Bind { socket, v6: false });
    }
    let mut counts = (0, 0);
    for _ in 0..400 {
        match events.recv_timeout(SOON).unwrap() {
            FromRelay::Bound { .. } => counts.0 += 1,
            FromRelay::Gone { .. } => counts.1 += 1,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(counts, (256, 144));
    for query in 0..200 {
        greedy.send(ToRelay::Resolve {
            query,
            name: "x y".to_owned(),
        });
        greedy.send(ToRelay::Resolve {
            query,
            name: "printer.local".to_owned(),
        });
    }
    for _ in 0..400 {
        let answer = events.recv_timeout(SOON).unwrap();
        assert!(matches!(answer, FromRelay::Resolved { ips, .. } if ips.is_empty()));
    }
    // Another page does not notice.
    let (page, events) = page(&relay);
    page.send(ToRelay::Bind {
        socket: 0,
        v6: false,
    });
    bound(&events);
}

#[test]
fn addresses_are_hidden_behind_names() {
    // Two browsers, so the names have to go through the network.
    let relays = [0, 1].map(|_| Relay::start(Options::default()).unwrap());
    let (page, events) = page(&relays[0]);
    page.send(ToRelay::Bind {
        socket: 1,
        v6: false,
    });
    let (_, ip, name) = bound(&events);
    let name = name.unwrap();
    assert_eq!(ip, None);
    assert!(name.ends_with(".local"));
    page.show_addresses(true);
    page.send(ToRelay::Bind {
        socket: 2,
        v6: false,
    });
    let (_, ip, no_name) = bound(&events);
    assert_eq!(no_name, None);

    let (other, answers) = self::page(&relays[1]);
    other.send(ToRelay::Resolve {
        query: 7,
        name: name.to_uppercase().replace(".LOCAL", ".local"),
    });
    match answers.recv_timeout(SOON).unwrap() {
        FromRelay::Resolved { query: 7, ips } => assert_eq!(ips, [ip.unwrap()]),
        other => panic!("{other:?}"),
    }
    // One that nobody has made, and one that is gone.
    drop(page);
    // Another answer to the first question may still be on its way.
    thread::sleep(Duration::from_millis(500));
    other.send(ToRelay::Resolve { query: 8, name });
    match answers.recv_timeout(SOON).unwrap() {
        FromRelay::Resolved { query: 8, ips } => assert!(ips.is_empty(), "{ips:?}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn browsers_find_each_other_by_name() {
    let relays = [0, 1].map(|_| Relay::start(Options::default()).unwrap());
    let calls = [calls(&relays[0], false), calls(&relays[1], false)];
    let mut pair = Pair::with(calls, &common::config());
    pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait("open", 20, |sides| {
        sides.iter().all(|side| !side.opened.is_empty())
    });
    let own = Relay::start(Options::default()).unwrap();
    let (page, events) = page(&own);
    page.show_addresses(true);
    page.send(ToRelay::Bind {
        socket: 1,
        v6: false,
    });
    let ip = bound(&events).1.unwrap().to_string();
    for side in &pair.sides {
        assert!(!side.candidates.is_empty());
        for candidate in &side.candidates {
            assert!(candidate.candidate.contains(".local "), "{candidate:?}");
        }
        assert!(
            !side
                .peer
                .local_description(false)
                .unwrap()
                .sdp
                .contains(&ip)
        );
        // Nor do the numbers tell it.
        let (sender, stats) = mpsc::channel();
        side.peer
            .handle()
            .stats(move |stats| sender.send(stats).unwrap());
        let stats = format!("{:?}", stats.recv_timeout(SOON).unwrap());
        assert!(!stats.contains(&ip), "{stats}");
    }
}

/// A TURN server with one client and its one address.
struct Client {
    server: Mutex<Server>,
    lent: UdpSocket,
}

impl Client {
    fn new() -> Arc<Client> {
        let lent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let relayed = lent.local_addr().unwrap();
        Arc::new(Client {
            server: Mutex::new(Server {
                relayed,
                ..Server::new()
            }),
            lent,
        })
    }

    fn handle(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut server = self.server.lock().unwrap();
        let answer = server.handle(bytes);
        for (to, data) in std::mem::take(&mut server.got) {
            _ = self.lent.send_to(&data, to);
        }
        answer
    }

    /// Hands what comes from the others to the client. For ever, since it is a test.
    fn pass_back(self: Arc<Client>, mut send: impl FnMut(Vec<u8>) + Send + 'static) {
        thread::spawn(move || {
            let mut buffer = [0; 2048];
            while let Ok((length, from)) = self.lent.recv_from(&mut buffer) {
                let channels = &self.server.lock().unwrap().channels;
                // A server drops what comes from strangers.
                if let Some((channel, _)) = channels.iter().find(|(_, known)| *known == from) {
                    send(on_channel(*channel, &buffer[..length]));
                }
            }
        });
    }
}

fn udp_server() -> SocketAddr {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let address = socket.local_addr().unwrap();
    thread::spawn(move || {
        let mut clients: Vec<(SocketAddr, Arc<Client>)> = Vec::new();
        let mut buffer = [0; 2048];
        while let Ok((length, from)) = socket.recv_from(&mut buffer) {
            let known = clients
                .iter()
                .find(|(known, _)| *known == from)
                .map(|(_, client)| client.clone());
            let client = known.unwrap_or_else(|| {
                let client = Client::new();
                clients.push((from, client.clone()));
                let socket = socket.clone();
                client
                    .clone()
                    .pass_back(move |data| _ = socket.send_to(&data, from));
                client
            });
            if let Some(answer) = client.handle(&buffer[..length]) {
                socket.send_to(&answer, from).unwrap();
            }
        }
    });
    address
}

/// Cuts a stream into messages.
fn serve_stream(client: &Client, unread: &mut Vec<u8>) -> Vec<u8> {
    let mut answers = Vec::new();
    while let Some(&[first, _, high, low]) = unread.first_chunk::<4>() {
        let length = usize::from(u16::from_be_bytes([high, low]));
        let (length, padded) = match first {
            0x40.. => (length + 4, (length + 4).next_multiple_of(4)),
            _ => (length + 20, length + 20),
        };
        if unread.len() < padded {
            break;
        }
        answers.extend(client.handle(&unread[..length]).unwrap_or_default());
        unread.drain(..padded);
    }
    answers
}

fn pad(mut data: Vec<u8>) -> Vec<u8> {
    data.resize(data.len().next_multiple_of(4), 0);
    data
}

fn stream_server(tls: Option<Arc<rustls::ServerConfig>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let tls = tls.clone();
            thread::spawn(move || serve(stream, tls));
        }
    });
    address
}

fn serve(mut stream: TcpStream, tls: Option<Arc<rustls::ServerConfig>>) {
    let client = Client::new();
    let (sender, back) = mpsc::channel();
    client
        .clone()
        .pass_back(move |data| _ = sender.send(pad(data)));
    stream
        .set_read_timeout(Some(Duration::from_millis(2)))
        .unwrap();
    let mut tls = tls.map(|config| rustls::ServerConnection::new(config).unwrap());
    let mut unread = Vec::new();
    let mut buffer = [0; 5000];
    loop {
        let read = match &mut tls {
            None => stream.read(&mut buffer),
            Some(tls) => {
                if tls.wants_read() {
                    match tls.read_tls(&mut stream) {
                        Ok(0) => return,
                        Ok(_) => _ = tls.process_new_packets().unwrap(),
                        Err(_) => {}
                    }
                }
                tls.reader().read(&mut buffer)
            }
        };
        match read {
            Ok(0) => return,
            Ok(length) => unread.extend(&buffer[..length]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
        let mut out = serve_stream(&client, &mut unread);
        out.extend(back.try_iter().flatten());
        let sent = match &mut tls {
            None => stream.write_all(&out),
            // `rustls` takes only so much at once.
            Some(tls) => out.chunks(16384).chain([&[][..]]).try_for_each(|part| {
                tls.writer().write_all(part)?;
                while tls.wants_write() {
                    tls.write_tls(&mut stream)?;
                }
                Ok(())
            }),
        };
        if sent.is_err() {
            return;
        }
    }
}

/// The certificate is not what is tested here.
#[derive(Debug)]
struct Anybody;

impl ServerCertVerifier for Anybody {
    fn verify_server_cert(
        &self,
        _: &CertificateDer,
        _: &[CertificateDer],
        name: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        assert_eq!(name.to_str(), "turn.example");
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

fn tls() -> (Arc<rustls::ClientConfig>, Arc<rustls::ServerConfig>) {
    let provider = Arc::new(sanderling_crypto::provider());
    let certificate = Certificate::generate(None).unwrap();
    let client = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anybody))
        .with_no_client_auth();
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.der().to_vec().into()],
            PrivatePkcs8KeyDer::from(certificate.key.clone()).into(),
        )
        .unwrap();
    (Arc::new(client), Arc::new(server))
}

#[test]
fn servers_pass_packets_on() {
    let (client, server) = tls();
    let options = Options {
        tls: Some(client),
        resolver: Some(Arc::new(|name| match name {
            "turn.example" => vec!["127.0.0.1".parse().unwrap()],
            _ => Vec::new(),
        })),
        loopback_for_tests: true,
        may_connect: None,
    };
    let ways = [
        ("turn", "udp", udp_server().port()),
        ("turn", "tcp", stream_server(None).port()),
        ("turns", "tcp", stream_server(Some(server)).port()),
    ];
    for (scheme, transport, port) in ways {
        println!("{scheme} {transport}");
        let relay = Relay::start(options.clone()).unwrap();
        let config = Config {
            servers: vec![IceServer {
                urls: vec![
                    format!("{scheme}:turn.example:{port}?transport={transport}"),
                    "turn:nobody.example".into(),
                ],
                username: Some("user".into()),
                credential: Some("pass".into()),
            }],
            only_relays: true,
            ..common::config()
        };
        let mut pair = Pair::with([calls(&relay, true), calls(&relay, true)], &config);
        let id = pair.sides[0]
            .peer
            .add_track(Kind::Audio, "sound", &[])
            .unwrap();
        let channel = pair.sides[0]
            .peer
            .create_channel(ChannelOptions::default())
            .unwrap();
        pair.negotiate(0);
        pair.wait("open", 20, |sides| {
            sides.iter().all(|side| !side.opened.is_empty())
        });
        let sending = pair.sides[0].peer.sending(id).unwrap();
        for n in 0..50 {
            let handle = pair.sides[0].peer.handle();
            handle.write(opus(&sending.mid, sending.codecs[0].payload, n));
            handle.send(channel, true, vec![n as u8; 10_001]).unwrap();
        }
        pair.wait("all of it", 20, |sides| {
            sides[1].media.len() >= 45 && sides[1].messages.len() == 50
        });
        let is_done = |side: &Side| side.gathering == GatheringState::Complete;
        pair.wait("gathering", 20, |sides| sides.iter().all(is_done));
        for side in &pair.sides {
            assert_eq!(side.candidates.len(), 1, "{:?}", side.candidates);
            assert!(side.candidates[0].candidate.contains(" typ relay "));
            assert_eq!(side.errors, [("turn:nobody.example".to_owned(), 701)]);
        }
    }
}

#[test]
fn a_stun_server_tells_our_address() {
    let server = udp_server();
    let relay = Relay::start(Options {
        loopback_for_tests: true,
        ..Options::default()
    })
    .unwrap();
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let urls = vec![
        format!("stun:{server}"),
        format!("stun:{}", silent.local_addr().unwrap()),
    ];
    let config = Config {
        servers: vec![IceServer {
            urls: urls.clone(),
            ..IceServer::default()
        }],
        ..common::config()
    };
    let mut pair = Pair::with([calls(&relay, false), calls(&relay, false)], &config);
    pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait("gathering", 20, |sides| {
        sides
            .iter()
            .all(|side| side.gathering == GatheringState::Complete)
    });
    for side in &pair.sides {
        assert!(
            side.errors.contains(&(urls[1].clone(), 701)),
            "{:?}",
            side.errors
        );
        let found = side
            .candidates
            .iter()
            .find(|found| found.candidate.contains(" typ srflx "));
        // The test server makes one up. What it is near to must not be told.
        let found = &found.unwrap().candidate;
        assert!(
            found.contains(" 198.51.100.7 4000 typ srflx raddr 0.0.0.0 rport 0 "),
            "{found}"
        );
    }
    let sdp = pair.sides[0].peer.local_description(false).unwrap().sdp;
    assert!(sdp.contains(" typ srflx ") && sdp.contains("a=end-of-candidates\r\n"));
}
