//! Checks that a new page shows all at once, and that the page behind a link is on its way before
//! the button of the mouse is up again. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    AuthenticationRequest, DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, Preferences,
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 300;

const BLUE: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 128, 0, 255];
const RED: [u8; 4] = [255, 0, 0, 255];

/// Links in rows of 50 pixels.
const LINKS: &str = "<!DOCTYPE html><title>links</title><style>
    body { margin: 0; background: blue } a { display: block; height: 50px }
    </style><a href='/page'>1</a><a href='/account/sign-out'>2</a><a href='/not-kept'>3</a>
    <a href='/used' target='_blank'>4</a>
    <a href='/script' onclick='event.preventDefault()'>5</a>
    <a href='/private'>6</a>";

/// The last row is no link.
const MORE_LINKS: &str = "<!DOCTYPE html><title>more links</title><style>
    body { margin: 0 } a { display: block; height: 50px }
    </style><a href='/page'>1</a><a href='/account/sign-out'>2</a><a href='/item?hide'>3</a>";
const NO_LINK: usize = 5;

/// Says how long the page took to hear that the mouse has left the first link.
const PASSED: &str = "<script>
    let came;
    const link = document.querySelector('a');
    link.onmouseenter = () => came = performance.now();
    link.onmouseleave = () => document.title = `passed ${Math.round(performance.now() - came)}`;
    </script>";

/// Hears late that the mouse has left a link.
const BUSY: &str = "<script>
    document.querySelector('a').onmouseenter = () => setTimeout(() => {
      const start = performance.now();
      while (performance.now() - start < 500);
    });</script>";

/// Its script keeps the thread busy right after the first layout.
const ICON: &str = "<!DOCTYPE html><title>icon</title><body style='margin: 0; background: green'>
    <svg width=100 height=100 style='display: block'><rect width=100 height=100 fill=red /></svg>
    Text<script>
    requestAnimationFrame(() => setTimeout(() => {
      const start = performance.now();
      while (performance.now() - start < 1000);
    }))</script>";

/// The same with a lazy image that comes at once.
const LAZY: &str = "<!DOCTYPE html><title>lazy</title><body style='margin: 0; background: green'>
    <img src='/now.bmp' loading=lazy width=100 height=100 style='display: block'>Text<script>
    requestAnimationFrame(() => setTimeout(() => {
      const start = performance.now();
      while (performance.now() - start < 1000);
    }))</script>";

/// The same with text in a font that comes at once.
const FONT: &str = "<!DOCTYPE html><title>font</title><style>
    @font-face { font-family: Quick; src: url(/font.ttf) }</style>
    <body style='margin: 0; background: green; font-family: Quick'>
    <img src='/now.bmp' loading=lazy width=100 height=100 style='display: block'>Text<script>
    requestAnimationFrame(() => setTimeout(() => {
      const start = performance.now();
      while (performance.now() - start < 1000);
    }))</script>";

const PLAIN: &str = "<title>plain</title><style>html { background: #00f }</style>";

fn page_with_image(image: &str) -> String {
    format!(
        "<!DOCTYPE html><title>{image}</title><body style='margin: 0; background: green'>
        <img src='/{image}' width=100 height=100 style='display: block'>Text"
    )
}

/// A bitmap of one red pixel, see tests/loading.rs.
fn red_pixel() -> Vec<u8> {
    let mut file = vec![0; 58];
    file[..2].copy_from_slice(b"BM");
    for (position, value) in [
        (2, 58),
        (10, 54),
        (14, 40),
        (18, 1),
        (22, 1),
        (26, 1),
        (28, 24),
    ] {
        file[position] = value;
    }
    file[56] = 255;
    file
}

type Log = Arc<Mutex<Vec<String>>>;

fn serve(log: Log) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let log = log.clone();
            thread::spawn(move || answer(stream.unwrap(), &log));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream, log: &Log) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let Some(path) = first.split(' ').nth(1) else {
        return Ok(());
    };
    log.lock().unwrap().push(path.to_owned());
    let mut status = "200 OK";
    let mut headers = "";
    let (kind, body) = match path {
        "/links" => ("text/html", LINKS.as_bytes().to_vec()),
        "/more-links" => ("text/html", format!("{MORE_LINKS}{PASSED}").into_bytes()),
        "/busy-links" => ("text/html", format!("{MORE_LINKS}{BUSY}").into_bytes()),
        "/icon" => ("text/html", ICON.as_bytes().to_vec()),
        "/lazy" => ("text/html", LAZY.as_bytes().to_vec()),
        "/font" => ("text/html", FONT.as_bytes().to_vec()),
        "/font.ttf" => (
            "font/ttf",
            include_bytes!("../engine/webrender/res/Proggy.ttf").to_vec(),
        ),
        "/now.bmp" => ("image/bmp", red_pixel()),
        "/plain" => ("text/html", PLAIN.as_bytes().to_vec()),
        "/soon" => ("text/html", page_with_image("soon.bmp").into_bytes()),
        "/late" => ("text/html", page_with_image("late.bmp").into_bytes()),
        "/soon.bmp" => {
            thread::sleep(Duration::from_millis(20));
            ("image/bmp", red_pixel())
        }
        "/late.bmp" => {
            thread::sleep(Duration::from_secs(3));
            ("image/bmp", red_pixel())
        }
        "/not-kept" => {
            headers = "Cache-Control: no-store\r\n";
            ("text/html", format!("<title>{path}</title>").into_bytes())
        }
        "/private" => {
            status = "401 Unauthorized";
            headers = "WWW-Authenticate: Basic realm=\"x\"\r\n";
            ("text/html", format!("<title>{path}</title>").into_bytes())
        }
        _ => ("text/html", format!("<title>{path}</title>").into_bytes()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {kind}\r\n{headers}Content-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

/// What was in the place of the image, below it, and when.
type Picture = ([u8; 4], [u8; 4], Instant);

struct Page {
    context: Rc<SoftwareRenderingContext>,
    pictures: RefCell<Vec<Picture>>,
    /// How often the person was asked for a password.
    asked_for_password: Cell<usize>,
}

impl WebViewDelegate for Page {
    fn request_authentication(&self, _: WebView, _: AuthenticationRequest) {
        self.asked_for_password
            .set(self.asked_for_password.get() + 1);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        let size = DeviceIntSize::new(SIZE as i32, SIZE as i32);
        let area = DeviceIntRect::from_origin_and_size(DeviceIntPoint::zero(), size);
        let image = self.context.read_to_image(area).unwrap();
        self.pictures.borrow_mut().push((
            image.get_pixel(50, 50).0,
            image.get_pixel(250, 250).0,
            Instant::now(),
        ));
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
    url: Url,
    log: Log,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(
                Instant::now() < deadline,
                "{what}: {:?}",
                self.log.lock().unwrap()
            );
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn run_for(&self, time: Duration) {
        let end = Instant::now() + time;
        self.wait_until("", || Instant::now() >= end);
    }

    fn open(&self, path: &str, title: &str) {
        self.webview.load(self.url.join(path).unwrap());
        self.wait_for_title(title);
    }

    fn wait_for_title(&self, title: &str) {
        self.wait_until(title, || {
            self.webview.page_title().as_deref() == Some(title)
        });
    }

    fn mouse(&self, action: MouseButtonAction, row: usize) {
        let point = DevicePoint::new(5.0, row as f32 * 50.0 - 25.0);
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point.into());
        self.webview
            .notify_input_event(InputEvent::MouseButton(event));
        self.run_for(Duration::from_millis(300));
    }

    fn hover(&self, row: usize, time: Duration) {
        let point = DevicePoint::new(5.0, row as f32 * 50.0 - 25.0);
        let event = MouseMoveEvent::new(point.into());
        self.webview
            .notify_input_event(InputEvent::MouseMove(event));
        self.run_for(time);
    }

    /// How long the page saw the mouse over its first link when it only passed that.
    fn pass_link(&self) -> Duration {
        self.hover(1, Duration::from_millis(20));
        self.hover(NO_LINK, Duration::ZERO);
        let passed = || {
            let title = self.webview.page_title()?;
            title.strip_prefix("passed ")?.parse().ok()
        };
        self.wait_until("the mouse to leave the link", || passed().is_some());
        Duration::from_millis(passed().unwrap())
    }

    fn open_more_links(&self) {
        self.open("/more-links", "more links");
        self.run_for(Duration::from_millis(300));
        self.log.lock().unwrap().clear();
    }

    fn open_links(&self) {
        self.open("/links", "links");
        // Until the page before is gone, clicks go nowhere.
        self.run_for(Duration::from_millis(300));
        self.log.lock().unwrap().clear();
    }

    /// The addresses asked for since [`Self::open_links`], except icons.
    fn asked(&self) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|path| *path != "/favicon.ico")
            .cloned()
            .collect()
    }
}

/// The page with an image that comes soon must not show without it. On a slow machine "soon" can take
/// longer than the browser waits. Then the page may show without it, but not before.
fn check_came_at_once(pictures: &[Picture], start: Instant) {
    for (image, below, shown) in pictures {
        let has_waited = *shown - start >= Duration::from_millis(50);
        assert!(
            [(BLUE, BLUE), (RED, GREEN)].contains(&(*image, *below))
                || (*image, *below) == (GREEN, GREEN) && has_waited,
            "{image:?} {below:?} after {:?}",
            *shown - start
        );
    }
}

#[test]
fn pages_come_at_once() {
    let log = Log::default();
    let url = serve(log.clone());
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page {
        context: context.clone(),
        pictures: RefCell::default(),
        asked_for_password: Cell::default(),
    });
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(url.join("/links").unwrap())
        .build();
    let browser = Browser {
        servo,
        webview,
        page,
        url,
        log,
    };
    let pictures = &browser.page.pictures;

    // An image that comes soon: the old page stays until all of the new one can show.
    browser.open_links();
    // The first picture of all can take a while on a slow machine.
    browser.wait_until("the first page", || {
        matches!(pictures.borrow().last(), Some((BLUE, BLUE, _)))
    });
    pictures.borrow_mut().clear();
    let start = Instant::now();
    browser.open("/soon", "soon.bmp");
    browser.wait_until("the page with its image", || {
        matches!(pictures.borrow().last(), Some((RED, GREEN, _)))
    });
    check_came_at_once(&pictures.borrow(), start);

    // A picture that is asked for shows the page that is there, even if that is a plain one, and not
    // the one before it, which stays on the screen for a moment.
    let picture = Rc::new(Cell::new(None));
    browser.webview.load(browser.url.join("/plain").unwrap());
    browser.wait_for_title("plain");
    let result = picture.clone();
    browser.webview.take_screenshot(None, move |image| {
        result.set(Some(image.unwrap().get_pixel(250, 250).0));
    });
    browser.wait_until("the picture", || picture.get().is_some());
    assert_eq!(picture.get(), Some(BLUE));

    // A page of one plain colour stays as well.
    browser.open("/plain", "plain");
    browser.wait_until("the plain page", || {
        matches!(pictures.borrow().last(), Some((BLUE, BLUE, _)))
    });
    pictures.borrow_mut().clear();
    let start = Instant::now();
    browser.open("/soon", "soon.bmp");
    browser.wait_until("the page after a plain one", || {
        matches!(pictures.borrow().last(), Some((RED, GREEN, _)))
    });
    check_came_at_once(&pictures.borrow(), start);

    // Icons that are part of the page come with its text, also when a script is in the way.
    browser.open_links();
    pictures.borrow_mut().clear();
    browser.open("/icon", "icon");
    browser.wait_until("the page with its icon", || {
        matches!(pictures.borrow().last(), Some((RED, GREEN, _)))
    });
    for (icon, below, _) in pictures.borrow().iter() {
        assert!(
            [(BLUE, BLUE), (RED, GREEN)].contains(&(*icon, *below)),
            "{icon:?} {below:?}"
        );
    }

    // So do lazy images that are in view.
    browser.open_links();
    pictures.borrow_mut().clear();
    let start = Instant::now();
    browser.open("/lazy", "lazy");
    browser.wait_until("the page with its lazy image", || {
        matches!(pictures.borrow().last(), Some((RED, GREEN, _)))
    });
    check_came_at_once(&pictures.borrow(), start);

    // Neither does a font that comes at once leave them behind the script.
    browser.open_links();
    pictures.borrow_mut().clear();
    browser.open("/font", "font");
    browser.wait_until("the page with its font and image", || {
        matches!(pictures.borrow().last(), Some((RED, GREEN, _)))
    });
    let first = (pictures.borrow().iter())
        .find(|(_, below, _)| *below == GREEN)
        .map(|(_, _, shown)| *shown);
    let without_image = pictures.borrow().last().unwrap().2 - first.unwrap();
    assert!(
        without_image < Duration::from_millis(500),
        "{without_image:?}"
    );

    // An image that takes long does not hold up the rest.
    browser.open_links();
    pictures.borrow_mut().clear();
    let start = Instant::now();
    browser.open("/late", "late.bmp");
    browser.wait_until("the page without its image", || {
        matches!(pictures.borrow().last(), Some((_, GREEN, _)))
    });
    let (image, _, shown) = *pictures.borrow().last().unwrap();
    assert_eq!(image, GREEN);
    assert!(
        shown - start < Duration::from_secs(1),
        "{:?}",
        shown - start
    );

    // The page behind a link is there before the click, and is not fetched again.
    browser.open_links();
    browser.mouse(MouseButtonAction::Down, 1);
    assert_eq!(browser.asked(), ["/page"]);
    browser.mouse(MouseButtonAction::Up, 1);
    browser.wait_for_title("/page");
    assert_eq!(browser.asked(), ["/page"]);

    // The next time it is out of date.
    browser.open_links();
    browser.open("/page", "/page");
    assert_eq!(browser.asked(), ["/page"]);

    // Not for links that do something, and not for those that open elsewhere.
    browser.open_links();
    browser.mouse(MouseButtonAction::Down, 2);
    assert!(browser.asked().is_empty());
    browser.mouse(MouseButtonAction::Up, 2);
    browser.wait_for_title("/account/sign-out");
    browser.open_links();
    browser.mouse(MouseButtonAction::Down, 4);
    assert!(browser.asked().is_empty());
    browser.mouse(MouseButtonAction::Up, 4);

    // Nobody is asked for a password before the page is opened.
    browser.open_links();
    browser.mouse(MouseButtonAction::Down, 6);
    assert!(browser.asked().contains(&"/private".to_owned()));
    assert_eq!(browser.page.asked_for_password.get(), 0);
    browser.mouse(MouseButtonAction::Up, 6);
    browser.wait_for_title("/private");
    assert_eq!(browser.page.asked_for_password.get(), 1);

    // What may not be kept is there for the click, and for nothing after it.
    browser.open_links();
    browser.mouse(MouseButtonAction::Down, 3);
    browser.mouse(MouseButtonAction::Up, 3);
    browser.wait_for_title("/not-kept");
    assert_eq!(browser.asked(), ["/not-kept"]);
    browser.open_links();
    browser.open("/not-kept", "/not-kept");
    assert_eq!(browser.asked(), ["/not-kept"]);

    // Where links open no pages, this stops.
    browser.open_links();
    for _ in 0..3 {
        browser.mouse(MouseButtonAction::Down, 5);
        browser.mouse(MouseButtonAction::Up, 5);
    }
    assert_eq!(browser.asked(), ["/script", "/script"]);

    // The mouse only passes a link, or stays over some that may do something.
    let long = Duration::from_millis(600);
    // On a slow machine, passing it can take as long as staying.
    let has_passed = (0..20).any(|_| {
        browser.open_more_links();
        browser.pass_link() < Duration::from_millis(100)
    });
    assert!(has_passed, "this machine is too slow");
    browser.run_for(long);
    browser.hover(2, long);
    browser.hover(3, long);
    browser.hover(NO_LINK, long);
    assert!(browser.asked().is_empty(), "{:?}", browser.asked());

    // It stays over a page, which is there before the button is down. Coming back to the link soon
    // does not fetch it again.
    browser.hover(1, long);
    assert_eq!(browser.asked(), ["/page"]);
    browser.hover(NO_LINK, Duration::from_millis(100));
    browser.hover(1, long);
    assert_eq!(browser.asked(), ["/page"]);
    browser.mouse(MouseButtonAction::Down, 1);
    browser.mouse(MouseButtonAction::Up, 1);
    browser.wait_for_title("/page");
    assert_eq!(browser.asked(), ["/page"]);

    // A busy page hears late that the mouse has left. That does not count as staying.
    browser.open("/busy-links", "more links");
    for _ in 0..8 {
        browser.hover(1, Duration::from_millis(20));
        browser.hover(NO_LINK, long);
    }
    browser.open_more_links();
    browser.hover(1, long);
    assert_eq!(browser.asked(), ["/page"]);

    // Somebody who reads with the mouse and opens nothing is not guessed about for long.
    browser.open_more_links();
    for _ in 0..8 {
        browser.hover(1, long);
        browser.hover(NO_LINK, Duration::from_millis(50));
    }
    let guesses = browser.asked().len();
    assert!((1..8).contains(&guesses), "{guesses}");
    // Until what was fetched is too old to be used.
    browser.hover(NO_LINK, Duration::from_secs(6));
    browser.hover(1, long);
    assert_eq!(browser.asked().len(), guesses);
}
