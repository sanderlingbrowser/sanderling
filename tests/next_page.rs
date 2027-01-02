//! Checks the page that is loaded before its link is clicked: that it is made when the mouse comes to
//! the link, that what it writes and sends waits for the click, that the click then shows it, and that
//! going back and forward works between the two. Needs a screen and xdotool.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The tabs, the address and the bookmarks.
const ABOVE: f64 = 110.0;
const TIMEOUT: Duration = Duration::from_secs(20);

/// Tells again and again what it can see of what the next page writes.
const HOME: &str = "<!DOCTYPE html><title>Home</title><style>
a, button { position: absolute; left: 400px; width: 160px; height: 30px; background: #fd4 }
</style>
<a href=/next style='top: 300px'>Next</a>
<a href='/next?ref=home' style='top: 30px'>Says where it is</a>
<a href=/swap style='top: 250px' onclick='history.pushState(0, ``, `/${Math.random()}`); return false'>Swap</a>
<a href=/logout style='top: 400px'>Sign out</a>
<a href='/next?id=1' style='top: 500px'>With a parameter</a>
<a href=/file style='top: 600px'>A file</a>
<button style='top: 100px' onclick='localStorage.other = 1'>Write</button>
<form method=post action=/next><button style='top: 200px'>Send</button></form>
<a href=/busy style='top: 680px'>Busy</a>
<script>
let heard = 0;
sessionStorage.from = 'home';
onmousedown = () => sessionStorage.late = 'late';
onstorage = () => heard++;
const channel = new BroadcastChannel('a');
channel.onmessage = () => heard++;
onpagehide = event => fetch('/left/' + event.persisted, { keepalive: true });
onpageshow = event => { if (event.persisted) fetch('/back/home/' + sessionStorage.next); };
setInterval(() => fetch(`/sees/${document.cookie || 'no cookie'}/${localStorage.next}/${heard}`), 200);
</script>";

const NEXT: &str = "<!DOCTYPE html><title>Next</title><p>The next page<script>
const made = Math.random();
document.cookie = 'script=1';
const tell = what => fetch([`/${what}`, document.prerendering, document.visibilityState,
    document.cookie.split('; ').sort().join(), localStorage.next, sessionStorage.from,
    document.referrer.length > 0, made, sessionStorage.late].join('/'));
localStorage.next = sessionStorage.next = 'yes';
tell('loaded');
fetch('/from/' + encodeURIComponent(document.referrer.slice(location.origin.length)));
fetch('/post', { method: 'POST', body: 'hello' });
navigator.sendBeacon('/beacon', 'hello');
document.onprerenderingchange = () => tell('opened');
onpageshow = event => { if (event.persisted) tell('back'); };
window.open('/window');
Object.assign(document.createElement('a'), { href: '/saved', download: 'a' }).click();
navigator.locks.request('a', () => fetch('/waited/lock'));
const channel = new BroadcastChannel('a');
channel.onmessage = () => fetch('/waited/channel');
new BroadcastChannel('a').postMessage(1);
indexedDB.open('a').onsuccess = () => fetch('/waited/database');
caches.open('a').then(() => fetch('/waited/cache'));
(self.cookieStore?.set('b', '1') ?? new Promise(done => document.addEventListener('prerenderingchange', done))).then(() => fetch('/waited/cookie'));
const script = `fetch('${location.origin}/waited/worker', { mode: 'no-cors' })`;
new Worker(URL.createObjectURL(new Blob([script])));
document.body.append(Object.assign(document.createElement('iframe'),
    { src: `http://localhost:${location.port}/waited/frame` }));
</script>";

/// Lines of what was asked for: method, path, `Sec-Purpose`, cookies.
type Asked = Arc<Mutex<Vec<String>>>;

fn answer(mut stream: TcpStream, asked: &Asked) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let (mut purpose, mut cookies, mut length) = (String::new(), String::new(), 0);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(':') else {
            break;
        };
        let value = value.trim();
        match &*name.to_ascii_lowercase() {
            "sec-purpose" => purpose = value.to_owned(),
            "cookie" => cookies = value.to_owned(),
            "content-length" => length = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    reader.read_exact(&mut vec![0; length])?;
    let mut parts = first.split(' ');
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    asked
        .lock()
        .unwrap()
        .push(format!("{method} {path} [{purpose}] [{cookies}]"));
    let (headers, page) = match path {
        "/busy" if !purpose.is_empty() => ("", "<title>Busy</title><script>for (;;) {}</script>"),
        "/busy" => ("", "<title>Calm</title><script>fetch('/calm')</script>"),
        "/" | "/loud" => ("", HOME),
        "/quiet" => ("Referrer-Policy: origin\r\n", HOME),
        "/next" => ("Set-Cookie: server=1\r\n", NEXT),
        "/file" => ("Content-Disposition: attachment\r\n", "a file"),
        _ => ("", "<title>Other</title>"),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n{headers}Content-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

/// There is one mouse and one screen for all tests.
static SCREEN: Mutex<()> = Mutex::new(());

struct Browser {
    _screen: MutexGuard<'static, ()>,
    folder: PathBuf,
    asked: Asked,
    child: Child,
}

impl Browser {
    fn start(name: &str) -> Self {
        Self::start_with(name, "", &[])
    }

    fn start_with(name: &str, page: &str, variables: &[(&str, &str)]) -> Self {
        let screen = SCREEN.lock().unwrap_or_else(|error| error.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/{page}", listener.local_addr().unwrap());
        let asked = Asked::default();
        let all = asked.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let asked = all.clone();
                thread::spawn(move || stream.and_then(|stream| answer(stream, &asked)));
            }
        });
        let folder = format!("sanderling-next-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        let _ = fs::remove_dir_all(&folder);
        let data = folder.join("sanderling");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("settings.json"), r#"{"updates": false, "whats_new": false, "guess_links": false}"#).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_sanderling"))
            .arg(address)
            .env("XDG_DATA_HOME", &folder)
            .env("SANDERLING_TEST_NEXT_PAGE", "1")
            .env("SANDERLING_USAGE", "0")
            .envs(variables.iter().copied())
            .spawn()
            .unwrap();
        let browser = Self { _screen: screen, folder, asked, child };
        browser.wait_for("GET /sees/");
        let windows = xdotool(&["search", "--onlyvisible", "--name", "Home"]);
        let window = windows.lines().last().expect("a window").to_owned();
        xdotool(&["windowmove", "--sync", &window, "0", "0"]);
        xdotool(&["windowsize", "--sync", &window, "1200", "850"]);
        // Without a window manager nobody else gives it the keyboard.
        xdotool(&["windowfocus", "--sync", &window]);
        thread::sleep(Duration::from_millis(500));
        browser
    }

    fn all(&self, start: &str) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|line| line.starts_with(start)).cloned().collect()
    }

    fn wait_for(&self, start: &str) -> String {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(line) = self.all(start).pop() {
                return line;
            }
            assert!(
                Instant::now() < deadline,
                "no {start} in {:#?}",
                self.asked.lock().unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// What the page at home says from now on.
    fn sees(&self) -> String {
        self.asked.lock().unwrap().retain(|line| !line.starts_with("GET /sees/"));
        thread::sleep(Duration::from_millis(300));
        self.wait_for("GET /sees/")
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn xdotool(arguments: &[&str]) -> String {
    let output = Command::new("xdotool").args(arguments).output().expect("xdotool");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Moves as a hand does, to a link at this height of the page.
fn move_to_link(top: f64) {
    let (from, to) = ((900.0, 800.0), (470.0, top + 15.0 + ABOVE));
    for step in 0..=36 {
        let t = f64::from(step) / 36.0;
        let t = t * t * t * (10.0 - 15.0 * t + 6.0 * t * t);
        let (x, y) = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        xdotool(&["mousemove", &format!("{x:.0}"), &format!("{y:.0}")]);
        thread::sleep(Duration::from_millis(14));
    }
}

fn field(line: &str, index: usize) -> String {
    let path = line.split(' ').nth(1).unwrap();
    path.split('/').nth(index).unwrap_or_default().to_owned()
}

#[test]
fn shows_what_it_has_prepared() {
    let browser = Browser::start("shows");
    move_to_link(300.0);
    let loaded = browser.wait_for("GET /loaded/");
    assert!(loaded.contains("/loaded/true/hidden/script=1,server=1/yes/home/true/"), "{loaded}");
    // The network says it too, for the page and what it asks for.
    assert!(loaded.contains("[prefetch;prerender] [server=1; script=1]"), "{loaded}");
    let page = browser.all("GET /next [prefetch;prerender]");
    assert_eq!(page.len(), 1, "{page:?}");

    // Nobody else sees what it has done.
    thread::sleep(Duration::from_millis(500));
    let sees = browser.sees();
    assert!(sees.contains("/sees/no%20cookie/undefined/0 "), "{sees}");
    assert_eq!(browser.all("POST "), Vec::<String>::new());
    assert_eq!(browser.all("GET /opened"), Vec::<String>::new());
    assert_eq!(browser.all("GET /waited"), Vec::<String>::new());
    assert_eq!(browser.all("GET /window").len(), 0);
    assert_eq!(browser.all("GET /saved").len(), 0);

    let count = browser.all("GET /next").len();
    xdotool(&["click", "1"]);
    let opened = browser.wait_for("GET /opened/");
    assert!(opened.contains("/opened/false/visible/"), "{opened}");
    assert!(opened.contains("/yes/home/true/"), "{opened}");
    assert!(opened.contains("[] [server=1; script=1]"), "{opened}");
    assert_eq!(field(&opened, 8), field(&loaded, 8), "it is another page");
    // The tab has one sessionStorage.
    assert_eq!(field(&opened, 9), "late", "{opened}");
    browser.wait_for("POST /post []");
    browser.wait_for("POST /beacon []");
    browser.wait_for("GET /left/true");
    for what in ["database", "cache", "cookie", "worker", "frame", "channel", "lock"] {
        browser.wait_for(&format!("GET /waited/{what} []"));
    }
    assert_eq!(browser.all("GET /next").len(), count, "it was loaded again");
    assert_eq!(browser.all("GET /window").len(), 0);

    // The page before has stopped.
    browser.sees_nothing();
    xdotool(&["key", "alt+Left"]);
    browser.wait_for("GET /back/home/yes ");
    let sees = browser.sees();
    assert!(sees.contains("/yes/"), "{sees}");
    xdotool(&["key", "alt+Right"]);
    let back = browser.wait_for("GET /back/false/");
    assert_eq!(field(&back, 8), field(&loaded, 8), "it is another page");
}

impl Browser {
    fn sees_nothing(&self) {
        thread::sleep(Duration::from_millis(300));
        self.asked.lock().unwrap().retain(|line| !line.starts_with("GET /sees/"));
        thread::sleep(Duration::from_millis(700));
        assert_eq!(self.all("GET /sees/"), Vec::<String>::new());
    }
}

#[test]
fn leaves_others_alone() {
    let browser = Browser::start("leaves");
    for top in [400.0, 500.0] {
        move_to_link(top);
        thread::sleep(Duration::from_secs(1));
    }
    assert_eq!(browser.all("GET /logout"), Vec::<String>::new());
    let asked = browser.all("GET /next?id=1 [prefetch;prerender]");
    assert_eq!(asked, Vec::<String>::new());

    // A page that is thrown away leaves nothing behind.
    move_to_link(300.0);
    browser.wait_for("GET /loaded/");
    move_to_link(600.0);
    browser.wait_for("GET /file [prefetch;prerender]");
    thread::sleep(Duration::from_millis(500));
    let sees = browser.sees();
    assert!(sees.contains("/sees/no%20cookie/undefined/0 "), "{sees}");
    assert_eq!(browser.all("POST "), Vec::<String>::new());

    // A file is no page. The click asks for it in the ordinary way.
    xdotool(&["click", "1"]);
    browser.wait_for("GET /file [] ");
}

/// Some sites only change the page that is there when a link is clicked. Then no page is prepared after
/// the second time.
#[test]
fn learns_that_a_site_swaps() {
    let browser = Browser::start("swaps");
    let prepared = || browser.all("GET /swap [prefetch;prerender]").len();
    for times in 1..=2 {
        move_to_link(250.0);
        thread::sleep(Duration::from_millis(700));
        assert_eq!(prepared(), times);
        xdotool(&["click", "1"]);
        thread::sleep(Duration::from_secs(1));
    }
    move_to_link(250.0);
    thread::sleep(Duration::from_secs(1));
    assert_eq!(prepared(), 2);

    // A parameter that only says where the link was does nothing else.
    drop(browser);
    let browser = Browser::start("where");
    move_to_link(30.0);
    browser.wait_for("GET /next?ref=home [prefetch;prerender]");
}

#[test]
fn ends_endless_scripts() {
    let browser = Browser::start("ends");
    move_to_link(680.0);
    browser.wait_for("GET /busy [prefetch;prerender]");
    // The page that shows shares the thread. It goes on when the time of the other is over.
    thread::sleep(Duration::from_secs(5));
    browser.sees();
    xdotool(&["click", "1"]);
    browser.wait_for("GET /calm [] ");
}

#[test]
fn is_only_for_a_link() {
    let browser = Browser::start("link");
    move_to_link(300.0);
    browser.wait_for("GET /loaded/");
    // A form for the same address has something to send.
    move_to_link(200.0);
    xdotool(&["click", "1"]);
    browser.wait_for("POST /next [] ");
}

#[test]
fn goes_when_others_write() {
    let browser = Browser::start("others");
    move_to_link(300.0);
    browser.wait_for("GET /loaded/true/");
    move_to_link(100.0);
    xdotool(&["click", "1"]);
    thread::sleep(Duration::from_millis(300));
    browser.asked.lock().unwrap().clear();
    move_to_link(300.0);
    xdotool(&["click", "1"]);
    // So the click asks again.
    browser.wait_for("GET /next [] ");
    browser.wait_for("GET /loaded/false/visible/");
}

#[test]
fn stays_off_when_it_costs_too_much() {
    for means in ["battery", "metered"] {
        let browser = Browser::start_with(means, "", &[("SANDERLING_TEST_MEANS", means)]);
        move_to_link(300.0);
        thread::sleep(Duration::from_secs(1));
        assert_eq!(browser.all("GET /next [prefetch;prerender]"), Vec::<String>::new());
        xdotool(&["click", "1"]);
        browser.wait_for("GET /loaded/false/visible/");
    }
}

/// Wikipedia, for example, wants others to know only its domain.
#[test]
fn says_where_it_comes_from_as_the_page_wants() {
    for (page, from) in [("loud", "%2Floud"), ("quiet", "%2F")] {
        let browser = Browser::start_with(page, page, &[]);
        move_to_link(300.0);
        browser.wait_for(&format!("GET /from/{from} [prefetch;prerender]"));
        xdotool(&["click", "1"]);
        browser.wait_for("GET /opened/");
    }
}
