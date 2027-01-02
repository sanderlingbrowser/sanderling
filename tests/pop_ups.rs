//! Checks which windows pages can open, with real clicks. All in one test, because a process can
//! have only one Servo.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::pop_ups::Gate;
use servo::{
    CreateNewWebViewRequest, DevicePoint, InputEvent, InputEventId, InputEventResult, JSValue,
    LoadStatus, MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent,
    NavigationRequest, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, TouchEvent, TouchEventType, TouchId, TouchPointerType, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Each part is 40 pixels high, and what a click on it does is in its number. The frames are from
/// another site. `open` alone would be that of the document in these.
const PAGE: &str = r#"<!DOCTYPE html><style>
body { margin: 0 } body > * { display: block; height: 40px; width: 200px; border: 0; padding: 0 }
</style>
<div onclick="window.open('/first'); window.open('/second')">0</div>
<div onmousedown="window.open('/down')" onclick="window.open('/up')">1</div>
<div onclick="setTimeout(() => window.open('/later'), 300)">2</div>
<a href="/link" target="_blank" onclick="window.open('/before')">3</a>
<form action="/form" target="_blank"><button>4</button></form>
<iframe src="OTHER/frame"></iframe>
<iframe src="OTHER/asks"></iframe>
<div onclick="frames[0].postMessage('open', '*')">7</div>
<div onclick="const page = window.open(''); setTimeout(() => page.location = '/moved', 100)">8</div>
<div>9</div>
<div ontouchend="active = navigator.userActivation.isActive; window.open('/touched')" style="height: 2000px">10</div>
<script>
onmessage = () => open('/for-frame');
open('/at-start');
document.querySelector('a').click();
</script>"#;

/// Opens two windows after a click, and one when it is asked to.
const FRAME: &str = "<!DOCTYPE html><body style='margin: 0; height: 40px' \
    onclick=\"window.open('/frame-first'); window.open('/frame-second')\">\
    <script>onmessage = ({ data }) => {\
        if (data === 'go') location = '/in-frame'; else open('/frame-asked') }</script>";

/// Has the page around it open the window, as sign-in buttons do.
const ASKS: &str = "<!DOCTYPE html><body style='margin: 0; height: 40px' \
    onclick=\"parent.postMessage('open', '*')\">";

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
    context: RefCell<Option<Rc<dyn RenderingContext>>>,
    gate: RefCell<Gate>,
    /// The paths of the windows, in order.
    opened: RefCell<Vec<String>>,
    blocked: RefCell<Vec<String>>,
    windows: RefCell<Vec<WebView>>,
    /// Where pages go, and whether that is for the whole page.
    went: RefCell<Vec<(String, bool)>>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_page_changed(&self, _: WebView) {
        self.gate.borrow_mut().clear();
    }

    fn notify_input_event_handled(&self, _: WebView, id: InputEventId, _: InputEventResult) {
        self.gate.borrow_mut().handled(id);
    }

    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        let path = request.url.path().to_owned();
        self.went.borrow_mut().push((path, request.is_top_level));
    }

    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        let url = request.url.clone();
        let path = url.as_ref().map_or("", |url| url.path()).to_owned();
        let mut gate = self.gate.borrow_mut();
        if !gate.opens(url.as_ref(), request.has_activation) {
            return self.blocked.borrow_mut().push(path);
        }
        self.opened.borrow_mut().push(path);
        let context = self.context.borrow().clone().unwrap();
        let window = request.builder(context).delegate(parent.delegate()).build();
        // It starts out on top of the page.
        window.hide();
        parent.set_focused(true);
        self.windows.borrow_mut().push(window);
    }
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream, other: &str) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let page = match first.split(' ').nth(1).unwrap_or_default() {
        "/" => PAGE.replace("OTHER", other),
        "/frame" => FRAME.to_owned(),
        "/asks" => ASKS.to_owned(),
        _ => String::new(),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
    url: Url,
}

impl Browser {
    fn wait_until(&self, what: &str, is_done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(
                Instant::now() < deadline,
                "waiting for {what}: opened {:?}, blocked {:?}",
                self.page.opened,
                self.page.blocked
            );
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Clicks on a part of the page, with what the browser knows about a link there. Returns what
    /// opened and what was blocked, once that many windows were asked for.
    fn click(&self, part: usize, link: Option<&str>, count: usize) -> (String, String) {
        self.page.opened.take();
        self.page.blocked.take();
        let point = DevicePoint::new(10.0, part as f32 * 40.0 + 10.0);
        let link = link.map(|link| self.url.join(link).unwrap());
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point.into())));
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            let event = MouseButtonEvent::new(action, MouseButton::Primary, point.into());
            let id = self
                .webview
                .notify_input_event(InputEvent::MouseButton(event));
            let mut gate = self.page.gate.borrow_mut();
            match action {
                MouseButtonAction::Down => gate.pressed(id, link.clone()),
                MouseButtonAction::Up => gate.released(id),
            }
        }
        let asked = || self.page.opened.borrow().len() + self.page.blocked.borrow().len();
        self.wait_until(&format!("part {part}"), || asked() >= count);
        // For any that should not come.
        let end = Instant::now() + Duration::from_millis(500);
        self.wait_until("a moment", || Instant::now() > end);
        let all = |paths: &RefCell<Vec<String>>| paths.borrow().join(" ");
        (all(&self.page.opened), all(&self.page.blocked))
    }

    fn wait(&self, time: u64) {
        let end = Instant::now() + Duration::from_millis(time);
        self.wait_until("a moment", || Instant::now() > end);
    }

    /// One finger on part 10, which moves up by so many steps. Only a tap is for the gate, see
    /// `touching.rs`.
    fn touch(&self, steps: usize) -> (String, String) {
        self.page.opened.take();
        self.page.blocked.take();
        let send = |kind, y: f32| {
            let point = DevicePoint::new(10.0, y).into();
            let touch = TouchEvent::new(kind, TouchId(1), point, TouchPointerType::Touch);
            self.webview.notify_input_event(InputEvent::Touch(touch))
        };
        send(TouchEventType::Down, 450.0);
        for step in 1..=steps {
            self.wait(40);
            send(TouchEventType::Move, 450.0 - 20.0 * step as f32);
        }
        let id = send(TouchEventType::Up, 450.0 - 20.0 * steps as f32);
        if steps == 0 {
            self.page.gate.borrow_mut().pressed(id, None);
        }
        let asked = || self.page.opened.borrow().len() + self.page.blocked.borrow().len();
        self.wait_until("a touch", || asked() >= 1);
        self.wait(500);
        let all = |paths: &RefCell<Vec<String>>| paths.borrow().join(" ");
        (all(&self.page.opened), all(&self.page.blocked))
    }

    fn evaluate(&self, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let setter = result.clone();
        self.webview
            .evaluate_javascript(script, move |value| _ = setter.replace(Some(value)));
        self.wait_until("a script", || result.borrow().is_some());
        result.take().unwrap().unwrap()
    }
}

#[test]
fn pages_need_a_click_for_each_window() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // Another site by its name.
    let other = format!("http://localhost:{port}");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let other = other.clone();
            thread::spawn(move || answer(stream.unwrap(), &other));
        }
    });
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 500)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            // The proxies of some computers do not reach this one.
            network_http_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    *page.context.borrow_mut() = Some(context.clone());
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(url.clone())
        .build();
    let browser = Browser {
        servo,
        webview,
        page,
        url,
    };
    browser.wait_until("page load", || browser.page.is_loaded.get());
    // The mouse can only press what has been painted.
    let painted = Instant::now() + Duration::from_millis(500);
    browser.wait_until("the page", || Instant::now() > painted);
    let is = |opened: &str, blocked: &str| (opened.to_owned(), blocked.to_owned());

    // Without a click. The link's own script comes first.
    assert_eq!(browser.page.opened.take(), [""; 0]);
    assert_eq!(
        browser.page.blocked.take(),
        ["/at-start", "/before", "/link"]
    );
    // A blocked window is null for the page, as in other browsers.
    assert_eq!(
        browser.evaluate("open('/x') === null"),
        JSValue::Boolean(true)
    );

    assert_eq!(browser.click(0, None, 2), is("/first", "/second"));
    assert_eq!(browser.click(1, None, 2), is("/down", "/up"));
    assert_eq!(browser.click(2, None, 1), is("/later", ""));
    // The link that was clicked opens, whatever else does.
    assert_eq!(browser.click(3, Some("/link"), 2), is("/before /link", ""));
    assert_eq!(browser.click(4, None, 1), is("/form", ""));
    assert_eq!(
        browser.click(5, None, 2),
        is("/frame-first", "/frame-second")
    );
    assert_eq!(browser.click(6, None, 1), is("/for-frame", ""));
    // A click elsewhere is not for a frame.
    assert_eq!(browser.click(7, None, 1), is("", "/frame-asked"));

    // A swipe is not good for a window, once the last click is over, but a tap is.
    browser.wait(5500);
    assert_eq!(browser.touch(6), is("", "/touched"));
    assert_eq!(browser.evaluate("active"), JSValue::Boolean(false));
    browser.wait(1500);
    browser.evaluate("scrollTo(0, 0)");
    browser.wait(500);
    assert_eq!(browser.touch(0), is("/touched", ""));
    assert_eq!(browser.evaluate("active"), JSValue::Boolean(true));

    // The browser hears where an empty window goes, and that this is not a frame.
    assert_eq!(browser.click(8, None, 1), is("", ""));
    let went = |path: &str, is_top_level| {
        let went = browser.page.went.borrow();
        went.contains(&(path.to_owned(), is_top_level))
    };
    browser.wait_until("the empty window", || went("/moved", true));
    browser.evaluate("frames[0].postMessage('go', '*')");
    browser.wait_until("the frame", || went("/in-frame", false));

    // The click was for the page before.
    assert_eq!(browser.click(9, None, 0), is("", ""));
    browser.webview.reload();
    browser.wait_until("the page again", || {
        browser.page.blocked.borrow().len() == 3
    });
    assert_eq!(browser.page.opened.take(), [""; 0]);
}
