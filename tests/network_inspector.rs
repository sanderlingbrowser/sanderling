//! What the developer tools hear of the network: the requests of a watched tab with those of its
//! frames and workers, while a filter blocks some of them, and nothing while nobody watches. With
//! processes of their own for pages and for the network, as in the browser. One test, because a
//! process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mzstd::{Compressor, EncoderConfig, Level};
use net::inspector::{self, Answered, Asked, News, Source, What};
use net::request_filter::{Action, RequestFilter, Verdict, set_request_filter};
use net_traits::request::Request;
use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, MouseButton,
    MouseButtonAction, MouseButtonEvent, MouseMoveEvent, Opts, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

const PAGE: &str = "<!DOCTYPE html><title>page</title>
<link rel=stylesheet href=/style.css><script src=/app.js></script>
<iframe src=/frame></iframe><script>
let socket;
const worker = new Worker('/worker.js');
function converse(port) {
    socket = new WebSocket(`ws://127.0.0.1:${port}/talk`);
    socket.onopen = () => { socket.send('hello'); socket.send(new Uint8Array([1, 2, 3])); };
    let left = 2;
    socket.onmessage = () => { if (--left === 0) socket.close(1000); };
}
const later = new AbortController();
</script>";
const FRAME: &str = "<!DOCTYPE html><script>fetch('/from-frame')</script>";
/// The link is where the mouse goes. Its color tells that the page was drawn.
const LINKS: &str = "<!DOCTYPE html><title>links</title><style>body { margin: 0 }
    a { display: block; height: 200px; background: rgb(0, 128, 0) }</style><a href=/behind-link>go</a>";
const JSON: &str = r#"{"some":"json"}"#;
/// More than is kept of one answer.
const LARGE: usize = 11 * 1024 * 1024;

fn packed() -> Vec<u8> {
    let config = EncoderConfig::new().with_level(Level::try_from(3).unwrap());
    Compressor::new(config).unwrap().compress(&unpacked()).unwrap()
}

fn unpacked() -> Vec<u8> {
    "again and ".repeat(5000).into_bytes()
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(text) = line.strip_prefix("content-length:") {
            length = text.trim().parse().unwrap();
        }
    }
    let mut sent = vec![0; length];
    reader.read_exact(&mut sent)?;
    let path = first.split(' ').nth(1).unwrap_or_default();
    let (mut status, mut more) = ("200 OK", "Cache-Control: no-store\r\n");
    let (kind, body) = match path {
        "/" => ("text/html", PAGE.into()),
        "/frame" => ("text/html", FRAME.into()),
        "/links" => ("text/html", LINKS.into()),
        // Looks different, so that one sees which of them is shown.
        "/first" => ("text/html", LINKS.replace("0, 128, 0", "0, 0, 128").into()),
        "/behind-link" => ("text/html", b"<title>behind</title>".to_vec()),
        "/style.css" => {
            // Otherwise the page asks again after it was fetched ahead.
            more = "Cache-Control: max-age=60\r\n";
            ("text/css", b"body { color: red }".to_vec())
        }
        "/app.js" => ("text/javascript", b"var app = 1".to_vec()),
        "/worker.js" => ("text/javascript", b"fetch('/from-worker')".to_vec()),
        "/echo" => ("text/plain", sent),
        "/large" => ("text/plain", vec![b'x'; LARGE]),
        "/packed" => {
            more = "Cache-Control: no-store\r\nContent-Encoding: zstd\r\n";
            ("text/plain", packed())
        }
        "/kept" => {
            more = "Cache-Control: max-age=600\r\n";
            ("application/json", JSON.into())
        }
        "/moved" => {
            (status, more) = ("302 Found", "Location: /to-here\r\n");
            ("text/plain", Vec::new())
        }
        "/page-moved" => {
            (status, more) = ("302 Found", "Location: /links\r\n");
            ("text/plain", Vec::new())
        }
        "/missing" => {
            status = "404 Not Found";
            ("text/plain", b"no".to_vec())
        }
        "/never" => {
            thread::sleep(Duration::from_secs(60));
            return Ok(());
        }
        _ => ("application/json", JSON.into()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {kind}\r\nX-Test: yes\r\n{more}\
         Content-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            thread::spawn(move || answer(stream.unwrap()));
        }
    });
    port
}

/// Sends back what a WebSocket gets.
fn echo() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut socket = tungstenite::accept(stream.unwrap()).unwrap();
            while let Ok(message) = socket.read() {
                if message.is_text() || message.is_binary() {
                    socket.send(message).unwrap();
                }
            }
        }
    });
    port
}

/// In place of the extensions.
#[derive(Default)]
struct Filter(Mutex<Vec<String>>);

impl RequestFilter for Filter {
    fn check(&self, request: &Request) -> Verdict {
        let path = request.current_url().path().to_owned();
        let action = match &*path {
            "/blocked" => Action::Block,
            _ => Action::Continue,
        };
        self.0.lock().unwrap().push(path);
        Verdict { action, headers: None }
    }

    fn check_early_page(&self, request: &Request) -> Verdict {
        self.check(request)
    }
}

struct Browser {
    servo: Servo,
    view: WebView,
    port: u16,
    news: RefCell<Vec<News>>,
}

impl Browser {
    fn wait_until(&self, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < deadline, "{what}: {:#?}", self.short());
            self.servo.spin_event_loop();
            self.news.borrow_mut().extend(inspector::take(|_| true));
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// What has come, for people.
    fn short(&self) -> Vec<String> {
        let news = self.news.borrow();
        news.iter()
            .map(|news| match &news.what {
                What::Asked(asked) => format!("{} asked {} {}", news.request, asked.kind, asked.url),
                What::Answered(answer) => format!("{} answered {}", news.request, answer.status),
                What::Sent(_) => format!("{} sent", news.request),
                what => format!("{} {what:?}", news.request).chars().take(200).collect(),
            })
            .collect()
    }

    fn run(&self, script: &str) -> Option<JSValue> {
        let answer = Rc::new(RefCell::new(None));
        let result = answer.clone();
        self.view
            .evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
        self.wait_until(script, || answer.borrow().is_some());
        answer.take().unwrap().ok()
    }

    fn open(&self, path: &str) {
        let url = format!("http://127.0.0.1:{}{path}", self.port);
        self.view.load(Url::parse(&url).unwrap());
    }

    /// All about the last request whose first address was this.
    fn request(&self, path: &str) -> Option<Vec<What>> {
        let news = self.news.borrow();
        let is_meant = |news: &&News| match &news.what {
            What::Asked(asked) => asked.redirect.is_none() && path_of(asked) == path,
            _ => false,
        };
        let name = &news.iter().rev().find(is_meant)?.request;
        let of_request = news.iter().filter(|news| news.request == *name);
        Some(of_request.map(|news| news.what.clone()).collect())
    }

    /// The same once it has ended.
    fn ended(&self, path: &str) -> Vec<What> {
        let mut found = None;
        self.wait_until(path, || {
            found = self.request(path);
            let last = found.as_ref().and_then(|all| all.last());
            matches!(last, Some(What::Finished(_) | What::Failed(_) | What::Closed))
        });
        found.unwrap()
    }

    fn fetch(&self, path: &str) -> Vec<What> {
        self.news.borrow_mut().clear();
        self.run(&format!("fetch('{path}').then(answer => answer.text()).catch(() => 0); 1"));
        self.ended(path)
    }

    fn body(&self, path: &str) -> Result<Vec<u8>, &'static str> {
        let news = self.news.borrow();
        let meant = news.iter().rev().find(|news| match &news.what {
            What::Asked(asked) => path_of(asked) == path,
            _ => false,
        });
        inspector::body(self.view.id(), &meant.unwrap().request)
    }

    fn count(&self, path: &str) -> usize {
        let news = self.news.borrow();
        news.iter()
            .filter(|news| matches!(&news.what, What::Asked(asked) if path_of(asked) == path))
            .count()
    }
}

fn path_of(asked: &Asked) -> String {
    Url::parse(&asked.url).map_or_else(|_| String::new(), |url| url.path().to_owned())
}

fn asked(all: &[What]) -> &Asked {
    all.iter()
        .find_map(|what| match what {
            What::Asked(asked) => Some(&**asked),
            _ => None,
        })
        .unwrap()
}

fn answered(all: &[What]) -> &Answered {
    all.iter()
        .rev()
        .find_map(|what| match what {
            What::Answered(answer) => Some(&**answer),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no answer: {all:#?}"))
}

fn header<'a>(headers: &'a inspector::Headers, name: &str) -> Option<&'a str> {
    let mut found = headers.iter().filter(|(other, _)| other == name);
    found.next().map(|(_, value)| value.as_str())
}

#[test]
fn the_requests_of_a_tab_are_told() {
    // SAFETY: no other thread is running yet that reads them.
    unsafe {
        std::env::set_var("SANDERLING_CONTENT_PROGRAM", env!("CARGO_BIN_EXE_sanderling"));
    }
    servo::KEEPS_SPARE_PROCESS.store(false, Ordering::Relaxed);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts { hard_fail: false, multiprocess: true, ..Opts::default() })
        .build();
    let filter = Arc::new(Filter::default());
    set_request_filter(Some(filter.clone()));
    let port = serve();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/first")).unwrap();
    let view = WebViewBuilder::new(&servo, context.clone()).url(url).build();
    let browser = Browser { servo, view, port, news: RefCell::default() };
    let tab = browser.view.id();
    let title = |title: &str| {
        browser.wait_until(title, || browser.view.page_title().as_deref() == Some(title));
    };

    // Nobody watches yet.
    title("links");
    assert!(browser.news.borrow().is_empty());

    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = wakes.clone();
    inspector::watch(tab, Arc::new(move || _ = counted.fetch_add(1, Ordering::Relaxed)));
    browser.open("/");
    title("page");
    for (path, kind) in [
        ("/", "Document"),
        ("/style.css", "Stylesheet"),
        ("/app.js", "Script"),
        ("/frame", "Document"),
        ("/worker.js", "Script"),
        ("/from-frame", "Fetch"),
        ("/from-worker", "Fetch"),
    ] {
        let all = browser.ended(path);
        assert_eq!(asked(&all).kind, kind, "{path}");
        assert_eq!((answered(&all).status, answered(&all).source), (200, Source::Network), "{path}");
        assert!(matches!(all.last(), Some(What::Finished(_))), "{path}");
        // Also if the parser has asked for it ahead.
        assert_eq!(browser.count(path), 1, "{path}: {:#?}", browser.short());
    }
    assert!(wakes.load(Ordering::Relaxed) > 0);
    let page = browser.request("/").unwrap();
    assert_eq!(asked(&page).frame, Some(inspector::frame_of(tab)));
    assert_eq!(asked(&browser.request("/frame").unwrap()).frame, None);
    let style = browser.request("/style.css").unwrap();
    assert_eq!(asked(&style).loader, asked(&page).loader);
    assert_eq!(asked(&style).document_url, asked(&page).url);
    assert_eq!(browser.body("/app.js").unwrap(), b"var app = 1");

    // Headers, times and sizes.
    let all = browser.fetch("/packed");
    let sent = all.iter().find_map(|what| match what {
        What::Sent(headers) => Some(headers),
        _ => None,
    });
    assert!(header(sent.unwrap(), "user-agent").is_some());
    let answer = answered(&all);
    assert_eq!(header(&answer.headers, "x-test"), Some("yes"));
    assert_eq!((&*answer.mime_type, answer.protocol), ("text/plain", Some("http/1.1")));
    let times = answer.times;
    assert!(times.asked <= times.sent.unwrap() && times.sent <= times.answered, "{times:?}");
    let Some(What::Finished(sizes)) = all.last() else { panic!("{all:#?}") };
    assert_eq!(sizes.decoded, unpacked().len() as u64);
    let length = packed().len() as u64;
    assert!((length..length + 500).contains(&sizes.transferred), "{sizes:?}, {length}");
    assert_eq!(browser.body("/packed").unwrap(), unpacked());

    // What the page sends.
    browser.run("fetch('/echo', { method: 'POST', body: 'some data' }).then(it => it.text()); 1");
    let all = browser.ended("/echo");
    assert_eq!(asked(&all).method, "POST");
    assert!(asked(&all).has_body);
    let name = {
        let news = browser.news.borrow();
        news.last().unwrap().request.clone()
    };
    assert_eq!(inspector::post_data(tab, &name).unwrap(), b"some data");
    assert_eq!(browser.body("/echo").unwrap(), b"some data");

    // A redirect is one request with two addresses.
    let all = browser.fetch("/moved");
    let hops: Vec<_> = all.iter().filter_map(|what| match what {
        What::Asked(asked) => Some(asked),
        _ => None,
    }).collect();
    assert_eq!(hops.len(), 2, "{:#?}", browser.short());
    assert_eq!(hops[1].redirect.as_ref().unwrap().status, 302);
    assert_eq!(path_of(hops[1]), "/to-here");
    assert_eq!(answered(&all).status, 200);

    // Failures. The filter still sees everything.
    assert_eq!(answered(&browser.fetch("/missing")).status, 404);
    let all = browser.fetch("/blocked");
    assert!(matches!(all.last(), Some(What::Failed(failed)) if failed.blocked.is_some()), "{all:#?}");
    browser.run("fetch('/never', { signal: later.signal }).catch(() => 0); 1");
    browser.wait_until("the request", || browser.request("/never").is_some());
    browser.run("later.abort(); 1");
    let all = browser.ended("/never");
    assert!(matches!(all.last(), Some(What::Failed(failed)) if failed.is_cancelled), "{all:#?}");
    let seen = filter.0.lock().unwrap().clone();
    for path in ["/", "/from-worker", "/blocked", "/never"] {
        assert!(seen.iter().any(|other| other == path), "{path}: {seen:?}");
    }

    // The cache, and none.
    assert_eq!(answered(&browser.fetch("/kept")).source, Source::Network);
    let all = browser.fetch("/kept");
    assert_eq!(answered(&all).source, Source::Cache);
    assert!(matches!(all.last(), Some(What::Finished(sizes)) if sizes.transferred == 0), "{all:#?}");
    assert_eq!(browser.body("/kept").unwrap(), JSON.as_bytes());
    inspector::turn_cache(tab, false);
    assert_eq!(answered(&browser.fetch("/kept")).source, Source::Network);
    inspector::turn_cache(tab, true);
    assert_eq!(answered(&browser.fetch("/kept")).source, Source::Cache);

    // Too large to be kept, but counted.
    let all = browser.fetch("/large");
    assert!(matches!(all.last(), Some(What::Finished(sizes)) if sizes.decoded == LARGE as u64));
    assert!(browser.body("/large").is_err());

    // A WebSocket.
    let echo = echo();
    browser.run(&format!("converse({echo}); 1"));
    let all = browser.ended("/talk");
    assert!(asked(&all).url.starts_with("ws://"), "{}", asked(&all).url);
    assert_eq!(answered(&all).status, 101);
    let words: Vec<_> = all.iter().filter_map(|what| match what {
        What::Said(words) => Some((words.is_from_page, words.is_text, words.bytes.clone())),
        _ => None,
    }).collect();
    let mut wanted = Vec::new();
    for is_from_page in [true, false] {
        wanted.push((is_from_page, true, b"hello".to_vec()));
        wanted.push((is_from_page, false, vec![1, 2, 3]));
    }
    // An answer can come before the second message has gone.
    let mut words = words;
    words.sort_by_key(|(is_from_page, is_text, _)| (!is_from_page, !is_text));
    assert_eq!(words, wanted);
    assert!(matches!(all.last(), Some(What::Closed)));

    // A page that comes from another address.
    browser.news.borrow_mut().clear();
    browser.open("/page-moved");
    title("links");
    let all = browser.ended("/page-moved");
    let last = all.iter().rev().find_map(|what| match what {
        What::Asked(asked) => Some(asked),
        _ => None,
    });
    assert_eq!(path_of(last.unwrap()), "/links");
    assert_eq!(last.unwrap().redirect.as_ref().unwrap().status, 302);

    // The page behind a link is fetched before it is opened, and is not taken for the tab's page.
    browser.news.borrow_mut().clear();
    let point = DevicePoint::new(50., 50.);
    let button = |action| {
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point.into());
        browser.view.notify_input_event(InputEvent::MouseButton(event));
    };
    // It is there for the mouse once it was drawn. Until then the page before is shown, and gets
    // what the mouse does.
    let titled = Instant::now();
    browser.wait_until("the drawn page", || {
        browser.view.paint();
        let size = DeviceIntSize::new(300, 200);
        let area = DeviceIntRect::from_origin_and_size(DeviceIntPoint::zero(), size);
        let pixels = context.read_to_image(area).unwrap();
        pixels.get_pixel(150, 150).0[..3] == [0, 128, 0]
    });
    println!("drawn {:?} after its title", titled.elapsed());
    browser.view.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point.into())));
    button(MouseButtonAction::Down);
    let all = browser.ended("/behind-link");
    assert_eq!((asked(&all).kind, asked(&all).frame.clone()), ("Prefetch", None));
    button(MouseButtonAction::Up);
    title("behind");
    browser.wait_until("the page's own request", || browser.count("/behind-link") == 2);
    let all = browser.ended("/behind-link");
    assert_eq!(asked(&all).kind, "Document");
    assert_eq!(answered(&all).source, Source::Early);
    assert!(all.iter().any(|what| matches!(what, What::Sent(_))));

    // Nobody watches any more.
    inspector::unwatch(tab);
    browser.news.borrow_mut().clear();
    browser.open("/links");
    title("links");
    assert!(browser.news.borrow().is_empty() && inspector::take(|_| true).is_empty());
}
