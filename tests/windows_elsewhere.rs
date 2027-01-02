//! Checks that pages send the windows of other sites on, as frames for paying or signing in do
//! with the page around them, and pages with the windows they have opened. And that they cannot
//! where other browsers forbid it: a frame nobody has clicked in cannot take visitors away.
//! All in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    CreateNewWebViewRequest, DevicePoint, InputEvent, JSValue, LoadStatus, MouseButton,
    MouseButtonAction, MouseButtonEvent, MouseMoveEvent, Preferences, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// How long to look whether something forbidden happens after all.
const REFUSED: Duration = Duration::from_millis(700);

/// The page, with a frame that fills it. It is from `shop`, unless its attributes say otherwise.
const PAGE: &str = "<style>*{margin:0}iframe{width:300px;height:200px;border:0;display:block}</style>\
    <script>window.mark = 'first';\
    onmessage = event => window.heard = event.data;</script>";

/// The frame. It does what is after the `?`, at a click if that begins with "click:".
const FRAME: &str = "<style>*{margin:0}</style><body style='height:200px;background:#cfc'>\
    <a id=link target=_top></a><form id=form method=post target=_top><input name=q value=1></form>\
    <script>const [how, code] = decodeURIComponent(location.search.slice(1)).split('|');\
    const act = () => { let answer = 'done';\
        try { eval(code) } catch (error) { answer = error.name }\
        parent.postMessage(answer, '*') };\
    if (how == 'click') onclick = event => { if (event.isTrusted) act() }; else act();\
    parent.postMessage('ready', '*');</script>";

type Requests = Arc<Mutex<Vec<String>>>;

/// Notes the path, the referrer and the body.
fn answer(mut stream: TcpStream, requests: &Requests) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
    let mut referrer = String::new();
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(": ") else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "referer" => referrer = value.split('?').next().unwrap().to_owned(),
            "content-length" => length = value.parse().unwrap(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let body = String::from_utf8_lossy(&body);
    let request = format!("{path} from {referrer} with {body}");
    requests.lock().unwrap().push(request);
    let page = match path.split('?').next() {
        Some("/page") => PAGE,
        Some("/frame") => FRAME,
        _ => "",
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n<!DOCTYPE html>{page}",
        page.len() + "<!DOCTYPE html>".len()
    )
}

struct Page {
    context: Rc<dyn RenderingContext>,
    windows: RefCell<Vec<WebView>>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, view: WebView) {
        view.paint();
    }

    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        let window = request
            .builder(self.context.clone())
            .delegate(parent.delegate())
            .build();
        self.windows.borrow_mut().push(window);
    }
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
    requests: Requests,
    shop: String,
    bank: String,
}

impl Browser {
    fn wait_until(&self, what: &str, is_done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(
                Instant::now() < deadline,
                "waiting for {what}: {:#?}",
                self.requests.lock().unwrap()
            );
            self.spin();
        }
    }

    fn spin(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    fn run(&self, view: &WebView, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let setter = result.clone();
        view.evaluate_javascript(script, move |value| *setter.borrow_mut() = Some(value));
        self.wait_until(script, || result.borrow().is_some());
        let result = result.take().unwrap();
        result.unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    fn wait_for(&self, view: &WebView, script: &str, text: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let value = self.run(view, script);
            if value == JSValue::String(text.to_owned()) {
                return;
            }
            assert!(Instant::now() < deadline, "{script}: {value:?}, not {text}");
        }
    }

    /// The first request for the path. Each path is used once.
    fn request(&self, path: &str) -> String {
        let start = format!("{path} from ");
        let find = || {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .find(|request| request.starts_with(&start))
                .cloned()
        };
        self.wait_until(path, || find().is_some());
        find().unwrap()[start.len()..].to_owned()
    }

    fn open(&self, address: &str) -> WebView {
        let view = WebViewBuilder::new(&self.servo, self.page.context.clone())
            .delegate(self.page.clone())
            .url(Url::parse(address).unwrap())
            .build();
        view.show();
        self.wait_until(address, || view.load_status() == LoadStatus::Complete);
        view
    }

    fn click(&self, view: &WebView) {
        let point = DevicePoint::new(100., 100.).into();
        view.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point)));
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
            view.notify_input_event(InputEvent::MouseButton(event));
        }
    }

    /// A page of `bank` with a frame that runs the script, at a click if it begins with "click|".
    /// Returns the page and what the frame has said about it.
    fn frame(&self, site: &str, sandbox: Option<&str>, script: &str) -> (WebView, String) {
        let view = self.open(&format!("{}/page", self.bank));
        let sandbox = sandbox.map_or(String::new(), |flags| format!("frame.sandbox = '{flags}';"));
        self.run(
            &view,
            &format!(
                "const frame = document.createElement('iframe'); {sandbox}
                frame.src = '{site}/frame?' + encodeURIComponent({script:?});
                document.body.append(frame); 0"
            ),
        );
        if script.starts_with("click|") {
            self.wait_for(&view, "window.heard", "ready");
            // The frame has to be on the screen for the mouse to find it.
            let deadline = Instant::now() + TIMEOUT;
            loop {
                self.click(&view);
                let pause = Instant::now() + Duration::from_millis(200);
                while Instant::now() < pause {
                    self.spin();
                }
                if self.address(&view) != format!("{}/page", self.bank) {
                    return (view, "gone".to_owned());
                }
                if let JSValue::String(heard) = self.run(&view, "window.heard")
                    && heard != "ready"
                {
                    return (view, heard);
                }
                assert!(Instant::now() < deadline, "no click for {script}");
            }
        }
        (view, String::new())
    }

    fn address(&self, view: &WebView) -> String {
        view.url().map(|url| url.to_string()).unwrap_or_default()
    }

    /// The frame sends the page there. Returns the request for it.
    fn goes(&self, sandbox: Option<&str>, script: &str, path: &str) -> String {
        let (view, heard) = self.frame(&self.shop, sandbox, script);
        assert!(matches!(&*heard, "" | "done" | "gone"), "{script}: {heard}");
        let request = self.request(path);
        self.wait_until(path, || self.address(&view).ends_with(path));
        request
    }

    /// The frame cannot send the page anywhere. Returns what its script got.
    fn stays(&self, site: &str, sandbox: Option<&str>, script: &str) -> String {
        let (view, heard) = self.frame(site, sandbox, script);
        let end = Instant::now() + REFUSED;
        while Instant::now() < end {
            self.spin();
        }
        assert_eq!(
            self.address(&view),
            format!("{}/page", self.bank),
            "{script}"
        );
        self.wait_for(&view, "window.mark", "first");
        heard
    }
}

#[test]
fn windows_of_other_sites() {
    // The two names are different sites.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Requests::default();
    let log = requests.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let log = log.clone();
            thread::spawn(move || answer(stream.unwrap(), &log));
        }
    });
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    let browser = Browser {
        servo: ServoBuilder::default()
            .preferences(Preferences {
                network_http_proxy_uri: String::new(),
                ..Preferences::default()
            })
            .build(),
        page: Rc::new(Page {
            context,
            windows: Default::default(),
        }),
        requests,
        shop: format!("http://127.0.0.1:{port}"),
        bank: format!("http://localhost:{port}"),
    };
    let (shop, bank) = (browser.shop.as_str(), browser.bank.as_str());

    // A frame somebody has clicked in may send the page around it anywhere, in every way.
    let from_shop = format!("{shop}/frame with ");
    let code = format!("click|top.location = '{shop}/a'");
    assert_eq!(browser.goes(None, &code, "/a"), from_shop);
    let code = format!("click|top.location.replace('{shop}/b')");
    assert_eq!(browser.goes(None, &code, "/b"), from_shop);
    let code = format!("click|link.href = '{shop}/c'; link.click()");
    assert_eq!(browser.goes(None, &code, "/c"), from_shop);
    let code = format!("click|open('{shop}/d', '_parent')");
    assert_eq!(browser.goes(None, &code, "/d"), from_shop);
    let code = format!("click|form.action = '{shop}/e'; form.submit()");
    let request = browser.goes(None, &code, "/e");
    assert_eq!(request, format!("{from_shop}q=1"));

    // Otherwise only to the site that is there, as after a payment that needed no more.
    let code = format!("now|top.location = '{bank}/f'");
    assert_eq!(browser.goes(None, &code, "/f"), format!("{shop}/ with "));
    let code = format!("now|top.location = '{shop}/refused'");
    browser.stays(shop, None, &code);
    let code = format!("now|link.href = '{shop}/refused'; link.click()");
    browser.stays(shop, None, &code);

    // Never with a page in the address, or a script for the page that is there.
    browser.stays(shop, None, "click|top.location = 'data:text/html,no'");
    let code = "click|top.location = 'javascript:window.mark = 1'";
    browser.stays(shop, None, code);

    // The `sandbox` attribute decides, also for frames of the same site.
    let code = format!("click|top.location = '{shop}/refused'");
    let alone = Some("allow-scripts allow-same-origin");
    assert_eq!(browser.stays(shop, alone, &code), "SecurityError");
    browser.stays(bank, Some("allow-scripts"), &code);
    let flags = "allow-scripts allow-same-origin allow-top-navigation-by-user-activation";
    let code = format!("click|top.location = '{shop}/g'");
    browser.goes(Some(flags), &code, "/g");

    // The page sends its frame on.
    let (view, _) = browser.frame(shop, None, "now|0");
    browser.wait_for(&view, "window.heard", "ready");
    browser.run(&view, &format!("frames[0].location = '{shop}/h'; 0"));
    browser.request("/h");
    assert_eq!(browser.address(&view), format!("{bank}/page"));

    // To another place in the same page, which stays there.
    let code = format!("now|top.location = '{bank}/page#place'");
    let (view, _) = browser.frame(shop, None, &code);
    browser.wait_for(&view, "location.hash", "#place");
    browser.wait_for(&view, "window.mark", "first");

    // A window that a page has opened, after it has gone to another site, and the way back.
    let opener = browser.open(&format!("{bank}/page"));
    let code = format!("window.child = open('{shop}/i', 'sign-in'); 0");
    browser.run(&opener, &code);
    assert_eq!(browser.request("/i"), format!("{bank}/ with "));
    let child = browser.page.windows.borrow()[0].clone();
    browser.wait_until("the window", || {
        child.load_status() == LoadStatus::Complete && browser.address(&child).ends_with("/i")
    });
    let code = format!("open('{shop}/j', 'sign-in') === child");
    assert_eq!(browser.run(&opener, &code), JSValue::Boolean(true));
    browser.request("/j");
    browser.wait_until("/j", || browser.address(&child).ends_with("/j"));
    assert_eq!(browser.page.windows.borrow().len(), 1);
    browser.run(&opener, &format!("child.location = '{shop}/k'; 0"));
    browser.request("/k");
    browser.wait_until("/k", || browser.address(&child).ends_with("/k"));
    browser.run(&child, &format!("opener.location = '{shop}/l'; 0"));
    browser.request("/l");
    browser.wait_until("/l", || browser.address(&opener).ends_with("/l"));

    let requests = browser.requests.lock().unwrap();
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("/refused"))
    );
}
