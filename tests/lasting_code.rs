//! Checks that machine code of a site is there after a restart, does the same, and is not used when it
//! should not be. Each start of the browser is a process of its own: this program, started again.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use servo::{
    MachineCodeOnDisk, Opts, Preferences, RenderingContext, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// What a start of the browser is to do, as `FOLDER|BUILD|ADDRESS|what else`.
const START: &str = "SANDERLING_TEST_START";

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

/// Serves a page and its script, which `/no-store` wants no copies of.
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
    let (head, body) = match path {
        "/script" => ("text/javascript", SCRIPT.to_owned()),
        "/no-store.js" => ("text/javascript\r\nCache-Control: private, no-store", SCRIPT.to_owned()),
        // As after an update of the site: other numbers, and a function more.
        "/changed.js" => (
            "text/javascript",
            format!("function added(a) {{ return a + 1; }}\n{}", SCRIPT.replace("1000003", "1000033")),
        ),
        "/changed" => ("text/html", "<!DOCTYPE html><script src=/changed.js></script>".to_owned()),
        "/inline" => ("text/html", format!("<!DOCTYPE html><script>{SCRIPT}</script>")),
        "/made" => (
            "text/html",
            "<!DOCTYPE html><script>fetch('/script').then(a => a.text()).then(t => (0, eval)(t))</script>".to_owned(),
        ),
        "/no-store" => ("text/html", "<!DOCTYPE html><script src=/no-store.js></script>".to_owned()),
        _ => ("text/html", "<!DOCTYPE html><script src=/script></script>".to_owned()),
    };
    let length = body.len();
    let stream = stream.get_mut();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {head}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
    )?;
    stream.flush()
}

/// This computer's address in its network.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // This sends nothing.
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

/// One start of the browser that opens one page.
fn start(what: &str) {
    let parts: Vec<_> = what.split('|').collect();
    let &[folder, build, address, then] = &parts[..] else { panic!("{what}") };
    // SAFETY: no other thread is running yet that reads it.
    unsafe { std::env::set_var("SANDERLING_CONTENT_PROGRAM", env!("CARGO_BIN_EXE_sanderling")) };
    if then != "off" {
        servo::keep_machine_code_on_disk(MachineCodeOnDisk {
            folder: folder.into(),
            build: build.into(),
            budget: 64 << 20,
            is_choosy: false,
        })
        .unwrap();
    }
    servo::count_machine_code();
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
    let wait_until = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    };
    let open = || {
        let page = Rc::new(Page::default());
        let view = WebViewBuilder::new(&servo, context.clone())
            .delegate(page.clone())
            .url(Url::parse(address).unwrap())
            .build();
        wait_until("the page", &|| {
            page.title.borrow().starts_with("result ") || page.has_crashed.get()
        });
        assert!(!page.has_crashed.get());
        (page, view)
    };
    let close = |view| {
        drop::<WebView>(view);
        let end = Instant::now() + Duration::from_secs(1);
        wait_until("a second", &|| Instant::now() >= end);
    };
    let (page, view) = open();
    if then.starts_with("forget") {
        servo.site_data_manager().forget_machine_code();
    }
    close(view);
    if then.ends_with("again") {
        // In another process, which would get what the first one has left in memory.
        close(open().1);
        println!("given: {}", servo::processes_with_stored_machine_code());
    }
    servo::save_machine_code();
    println!("title: {}", page.title.borrow());
}

/// A profile, in which the browser starts again and again.
struct Profile(PathBuf);

impl Profile {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("sanderling-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        Self(folder)
    }

    fn folder(&self) -> PathBuf {
        self.0.join("machine-code")
    }

    /// What came of the page, and how many functions had machine code from before.
    fn start(&self, build: &str, address: &str, then: &str) -> (String, u64) {
        fs::create_dir_all(&self.0).unwrap();
        let errors = self.0.join("errors.txt");
        let _ = fs::remove_file(&errors);
        let folder = self.folder();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "code_lasts_and_does_the_same", "--nocapture"])
            .env(START, format!("{}|{build}|{address}|{then}", folder.display()))
            .env("SANDERLING_PAGE_ERRORS", &errors)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{text}{}", String::from_utf8_lossy(&output.stderr));
        let title = text.lines().find_map(|line| Some(line.split_once("title: ")?.1));
        let counts = fs::read_to_string(&errors).unwrap_or_default();
        let found = counts.lines().filter_map(|line| {
            let (_, rest) = line.split_once("\"hits\":")?;
            rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
        });
        (title.unwrap().to_owned(), found.max().unwrap_or(0))
    }

    /// All files with code, without the key and the index.
    fn files(&self) -> Vec<PathBuf> {
        let files = fs::read_dir(self.folder()).into_iter().flatten().flatten();
        files.map(|file| file.path()).filter(|file| file.extension().is_some_and(|end| end == "code")).collect()
    }

    fn size(&self) -> u64 {
        self.files().iter().map(|file| fs::metadata(file).unwrap().len()).sum()
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn change(file: &Path, how: impl FnOnce(&mut Vec<u8>)) {
    let mut bytes = fs::read(file).unwrap();
    how(&mut bytes);
    fs::write(file, bytes).unwrap();
}

#[test]
fn code_lasts_and_does_the_same() {
    sanderling_crypto::provider().install_default().unwrap();
    if let Ok(what) = std::env::var(START) {
        return start(&what);
    }
    let Some(address) = own_address() else { return };
    let file = |end: &str| {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/engine/servo-net/tests/");
        fs::read(format!("{folder}{end}")).unwrap()
    };
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(&file("self_signed_certificate_for_testing.crt")).unwrap()],
            PrivateKeyDer::from_pem_slice(&file("privatekey_for_testing.key")).unwrap(),
        )
        .unwrap();
    let safe = format!("https://{address}:{}", serve(Some(Arc::new(config))));
    let open = format!("http://{address}:{}", serve(None));

    // The first start only notes the script, the second one makes code that lasts.
    let profile = Profile::new("lasting");
    let (result, found) = profile.start("a", &safe, "");
    assert_eq!(found, 0);
    assert!(profile.size() < 1000, "code of a script that was seen once");
    assert_eq!(profile.start("a", &safe, ""), (result.clone(), 0));
    assert!(profile.size() > 1000);
    let has_code = |profile: &Profile, build: &str| {
        let (now, found) = profile.start(build, &safe, "");
        assert_eq!(now, result);
        found > 0
    };
    assert!(has_code(&profile, "a"));
    let whole = fs::read(&profile.files()[0]).unwrap();

    // Nobody but this build in this profile made what it takes.
    let changes: [fn(&mut Vec<u8>); 3] = [
        |bytes| bytes.truncate(bytes.len() / 2),
        |bytes| {
            let middle = bytes.len() / 2;
            bytes[middle] ^= 1;
        },
        |bytes| bytes.clear(),
    ];
    for how in changes {
        let file = &profile.files()[0];
        fs::write(file, &whole).unwrap();
        change(file, how);
        assert!(!has_code(&profile, "a"));
    }
    let other = Profile::new("other");
    other.start("a", &safe, "");
    other.start("a", &safe, "");
    let theirs = other.files().remove(0);
    fs::write(&theirs, &whole).unwrap();
    assert!(!has_code(&other, "a"), "code of another profile");
    drop(other);

    // Another version of the browser begins anew.
    let profile = Profile::new("versions");
    for _ in 0..2 {
        profile.start("a", &safe, "");
    }
    assert!(!has_code(&profile, "b"));
    assert!(!has_code(&profile, "a"), "code of an older version");

    // The user deletes it while the page is open. That page leaves nothing afterwards.
    let profile = Profile::new("deleted");
    for _ in 0..2 {
        profile.start("a", &safe, "");
    }
    assert!(profile.size() > 1000);
    assert_eq!(profile.start("a", &safe, "forget").0, result);
    assert_eq!(profile.size(), 0);
    assert!(!has_code(&profile, "a"));

    // Nor for the next process of the site, which could write it to the disk.
    for _ in 0..2 {
        profile.start("a", &safe, "");
    }
    assert!(profile.size() > 1000);
    assert_eq!(profile.start("a", &safe, "forget again").0, result);
    assert!(profile.size() < 1000, "deleted code came back");

    // The site has changed its script. It has the functions that stayed the same, and does what it does now.
    let changed = format!("{safe}/changed");
    let expected = Profile::new("expected").start("a", &changed, "off").0;
    assert_ne!(expected, result);
    let profile = Profile::new("changed");
    for _ in 0..2 {
        profile.start("a", &safe, "");
    }
    for _ in 0..2 {
        let (now, found) = profile.start("a", &changed, "");
        assert_eq!(now, expected);
        assert!(found > 0);
    }

    // Off is as before: nothing is read or written.
    let profile = Profile::new("off");
    for _ in 0..3 {
        assert_eq!(profile.start("a", &safe, "off"), (result.clone(), 0));
    }
    assert!(!profile.folder().exists());

    // None of these may last.
    for page in [
        format!("{open}/"),
        format!("{safe}/inline"),
        format!("{safe}/made"),
        format!("{safe}/no-store"),
    ] {
        let profile = Profile::new("never");
        for _ in 0..3 {
            assert_eq!(profile.start("a", &page, ""), (result.clone(), 0), "{page}");
        }
        assert!(profile.size() < 1000, "{page}");
    }
}
