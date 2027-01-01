//! Checks that a page works the same with machine code that an earlier process of its site made, and
//! which pages leave such code. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use servo::{
    Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Runs a few functions often and says in its title what came of it.
const SCRIPT: &str = r#"{
    class Point {
        #weight = 3;
        constructor(x, y) { this.x = x; this.y = y; }
        weigh() { return this.#weight * this.x + this.y; }
    }
    function mix(text, points) {
        let sum = 0;
        for (const point of points)
            sum = (sum * 31 + point.weigh()) % 1000003;
        for (let i = 0; i < text.length; i++)
            sum = (sum * 33 + text.charCodeAt(i)) % 1000003;
        return sum;
    }
    function words(count) {
        const seen = new Map();
        for (let i = 0; i < count; i++) {
            const word = "w" + i % 17;
            seen.set(word, (seen.get(word) ?? 0) + i);
        }
        return [...seen].map(([word, sum]) => word + ":" + sum).join(" ");
    }
    function caught(value) {
        try {
            if (value % 3 === 0)
                throw new RangeError("no " + value);
            return value;
        } catch (error) {
            return error.message.length;
        }
    }
    let result = 0;
    for (let round = 0; round < 3000; round++) {
        const points = [new Point(round, 2), new Point(1.5, round), new Point(3, 4)];
        result = (result + mix(words(20), points) + caught(round)) % 1000003;
    }
    setTimeout(() => document.title = "result " + result, 700);
}"#;

#[derive(Default)]
struct Page {
    title: RefCell<String>,
    has_crashed: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        *self.title.borrow_mut() = title.unwrap_or_default();
    }

    fn notify_crashed(&self, _: WebView, _: String, _: Option<String>) {
        self.has_crashed.set(true);
    }
}

/// Serves the page with `http`, or with `https` if there is a certificate.
fn serve(tls: Option<Arc<ServerConfig>>) -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let (stream, tls) = (stream.unwrap(), tls.clone());
            thread::spawn(move || match tls {
                Some(tls) => {
                    let connection = ServerConnection::new(tls).unwrap();
                    answer(StreamOwned::new(connection, stream))
                },
                None => answer(stream),
            });
        }
    });
    port
}

/// `/to/ADDRESS` redirects to the address, and `/once` is a page that loads `/script` once. Everything
/// else is one that loads it twice: code of a script that loads for the first time is not kept.
fn answer(stream: impl Read + Write) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut first = String::new();
    stream.read_line(&mut first)?;
    let mut line = first.clone();
    while !line.trim().is_empty() {
        line.clear();
        stream.read_line(&mut line)?;
    }
    let path = first.split(' ').nth(1).unwrap_or_default();
    let html = "200 OK\r\nContent-Type: text/html";
    let load = r#"<!DOCTYPE html><script src="/script"></script>"#;
    let (head, body) = match (path.strip_prefix("/to/"), path) {
        (Some(to), _) => (format!("302 Found\r\nLocation: {to}"), String::new()),
        (_, "/script") => (
            "200 OK\r\nContent-Type: text/javascript".to_owned(),
            SCRIPT.to_owned(),
        ),
        (_, "/once") => (html.to_owned(), load.to_owned()),
        _ => (html.to_owned(), load.repeat(2)),
    };
    let length = body.len();
    let stream = stream.get_mut();
    write!(
        stream,
        "HTTP/1.1 {head}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
    )?;
    stream.flush()
}

/// This computer's address in its network: pages with `http` are trusted at the others.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // This sends nothing.
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

fn wait_until(servo: &Servo, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn the_code_of_an_earlier_process_does_the_same() {
    let errors = std::env::temp_dir().join(format!("sanderling-code-{}", std::process::id()));
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
        std::env::set_var("SANDERLING_PAGE_ERRORS", &errors);
    }
    sanderling_crypto::provider().install_default().unwrap();
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            hard_fail: false,
            ignore_certificate_errors: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    // What came of the page, and whether its process got code.
    let visit = |url: &str| {
        let before = servo::processes_with_stored_machine_code();
        let page = Rc::new(Page::default());
        let view = WebViewBuilder::new(&servo, context.clone())
            .delegate(page.clone())
            .url(Url::parse(url).unwrap())
            .build();
        wait_until(&servo, "the page", || {
            page.title.borrow().starts_with("result ") || page.has_crashed.get()
        });
        assert!(!page.has_crashed.get());
        drop(view);
        // For the end of its process.
        let end = Instant::now() + Duration::from_secs(1);
        wait_until(&servo, "a second", || Instant::now() >= end);
        let has_code = servo::processes_with_stored_machine_code() > before;
        (page.title.take(), has_code)
    };
    let forget = || servo.site_data_manager().forget_machine_code();

    let url = format!("http://127.0.0.1:{}/", serve(None));
    let once = format!("{url}once");
    let (result, has_code) = visit(&once);
    assert!(!has_code);
    // Sanderling: first-visit persistence saves compiled code on the first visit, so the second
    // visit to `/once` already receives stored machine code.
    assert_eq!(visit(&once), (result.clone(), true));
    assert_eq!(visit(&url), (result.clone(), true));
    assert_eq!(visit(&once), (result.clone(), true));
    for _ in 0..3 {
        assert_eq!(visit(&url), (result.clone(), true));
    }
    forget();
    assert_eq!(visit(&url), (result.clone(), false));

    // A process that had a page which others on the network can change leaves nothing.
    if let Some(address) = own_address() {
        let file = |end: &str| {
            let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/engine/servo-net/tests/");
            fs::read(format!("{folder}{end}")).unwrap()
        };
        let certificate = file("self_signed_certificate_for_testing.crt");
        let key = file("privatekey_for_testing.key");
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(&certificate).unwrap()],
                PrivateKeyDer::from_pem_slice(&key).unwrap(),
            )
            .unwrap();
        let safe = format!("https://{address}:{}", serve(Some(Arc::new(config))));
        let open = format!("http://{address}:{}", serve(None));
        for (first, leaves_code) in [
            (format!("{safe}/"), true),
            (format!("{safe}/to/{safe}/"), true),
            (format!("{safe}/to/{open}/"), false),
            (format!("{safe}/to/{open}/to/{safe}/"), false),
            (format!("{open}/to/{safe}/"), false),
        ] {
            forget();
            assert_eq!(visit(&first), (result.clone(), false), "{first}");
            let next = visit(&format!("{safe}/"));
            assert_eq!(next, (result.clone(), leaves_code), "{first}");
        }
    }

    let errors_text = fs::read_to_string(&errors).unwrap_or_default();
    assert!(
        !errors_text.contains("not from this build"),
        "{errors_text}"
    );
    let _ = fs::remove_file(errors);
}
