//! Checks what pages learn about the mouse, the screen and the time, which checks for robots look
//! at. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use euclid::{Box2D, Point2D, Size2D};
use servo::{
    DevicePoint, InputEvent, JSValue, LoadStatus, MouseButton, MouseButtonAction, MouseButtonEvent,
    MouseMoveEvent, Preferences, RenderingContext, ScreenGeometry, ScreenPoint, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Where the page is on the screen.
const CORNER: (f32, f32) = (300.0, 170.0);

/// A frame from another site, 100 pixels below the top and 50 from the left. It tells the page
/// around it what it sees.
const PAGE: &str = r#"<style>body { margin: 0 } iframe { border: 0; margin: 100px 0 0 50px }</style>
<iframe width=300 height=200 src="data:text/html,<!DOCTYPE html><style>body { margin: 0 }</style>
    <button style='width: 200px; height: 80px'>Hold</button><script>
    for (const type of ['mousemove', 'mousedown', 'mouseup', 'click'])
        document.querySelector('button').addEventListener(type, (event) => parent.postMessage([type,
            event.clientX, event.clientY, event.screenX, event.screenY,
            event.movementX, event.movementY, event.buttons].join(' '), '*'));
    new IntersectionObserver(([entry]) => {
        if (entry.isIntersecting) parent.postMessage('seen', '*');
    }).observe(document.querySelector('button'));
</script>"></iframe>
<div><template shadowrootmode=closed><iframe></iframe></template></div>
<script>
    const seen = [];
    let idle;
    onmessage = (event) => seen.push(event.data);
    requestIdleCallback((deadline) => idle = deadline.timeRemaining() > 0 && !deadline.didTimeout);
    cancelIdleCallback(requestIdleCallback(() => idle = 'not cancelled'));
</script>"#;

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        Some(ScreenGeometry {
            size: Size2D::new(1920, 1080),
            available_size: Size2D::new(1920, 1040),
            window_rect: Box2D::from_origin_and_size(Point2D::new(290, 60), Size2D::new(420, 520)),
        })
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.turn();
        }
    }

    fn wait(&self, duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            self.turn();
        }
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    fn move_mouse(&self, x: f32, y: f32) {
        let event = MouseMoveEvent::new(DevicePoint::new(x, y).into());
        let event = event.on_screen(Some(ScreenPoint::new(CORNER.0 + x, CORNER.1 + y)));
        self.webview
            .notify_input_event(InputEvent::MouseMove(event));
        self.wait(Duration::from_millis(100));
    }

    fn press(&self, action: MouseButtonAction, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
        let event = event.on_screen(Some(ScreenPoint::new(CORNER.0 + x, CORNER.1 + y)));
        self.webview
            .notify_input_event(InputEvent::MouseButton(event));
        self.wait(Duration::from_millis(100));
    }

    fn evaluate(&self, script: &str) -> String {
        let result = Rc::new(RefCell::new(None));
        let result_in_callback = result.clone();
        self.webview
            .evaluate_javascript(format!("String({script})"), move |value| {
                *result_in_callback.borrow_mut() = Some(value);
            });
        self.wait_until("script", || result.borrow().is_some());
        match result.borrow_mut().take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{other:?}: {script}"),
        }
    }
}

#[test]
fn pages_see_a_real_mouse_and_screen() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            dom_intersection_observer_enabled: true,
            user_agent: sanderling::identity::user_agent(),
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let url = Url::parse(&format!(
        "data:text/html,{}",
        percent_encoding::utf8_percent_encode(PAGE, percent_encoding::NON_ALPHANUMERIC)
    ));
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(url.unwrap())
        .build();
    let browser = Browser {
        servo,
        webview,
        page,
    };
    browser.wait_until("page load", || browser.page.is_loaded.get());
    // A frame that is on the screen notices that it is.
    browser.wait_until("the frame", || browser.evaluate("seen") == "seen");

    let expect = |script: &str, expected: &str| {
        assert_eq!(browser.evaluate(script), expected, "{script}");
    };
    expect(
        "[screen.width, screen.height, screen.availHeight, screen.orientation.type]",
        "1920,1080,1040,landscape-primary",
    );
    expect(
        "[screenX, screenY, outerWidth, outerHeight]",
        "290,60,420,520",
    );
    expect("[navigator.webdriver, navigator.maxTouchPoints]", "false,0");
    expect("[toolbar.visible, scrollbars === scrollbars]", "true,true");
    // The frame in the shadow tree is not one of the page's frames.
    expect("length", "1");
    expect("idle", "true");
    // Both clocks count from 1970.
    expect(
        "Math.abs(performance.timeOrigin + performance.now() - Date.now()) < 1000",
        "true",
    );
    expect(
        "Math.abs(performance.timing.navigationStart - performance.timeOrigin) < 1000",
        "true",
    );
    expect(
        "(() => {
            const context = document.createElement('canvas').getContext('2d');
            context.font = '40px sans-serif';
            const x = context.measureText('x'), g = context.measureText('g');
            return x.actualBoundingBoxAscent > 10 && x.actualBoundingBoxDescent < 3
                && g.actualBoundingBoxDescent > 3
                && x.fontBoundingBoxAscent === g.fontBoundingBoxAscent
                && x.fontBoundingBoxAscent > x.actualBoundingBoxAscent;
        })()",
        "true",
    );
    // A page without WebGL must get null, and go on. Drivers on Windows may not be able to share
    // textures, as in virtual machines.
    expect(
        if cfg!(not(feature = "webgl")) {
            "document.createElement('canvas').getContext('webgl') === null"
        } else if cfg!(windows) {
            "document.createElement('canvas').getContext('webgl') !== undefined"
        } else {
            "!!document.createElement('canvas').getContext('webgl')"
        },
        "true",
    );

    browser.evaluate("seen.length = 0");
    browser.move_mouse(70.0, 120.0);
    browser.move_mouse(75.0, 118.0);
    browser.press(MouseButtonAction::Down, 75.0, 118.0);
    // Held, with a hand that is not still.
    browser.move_mouse(115.0, 130.0);
    browser.press(MouseButtonAction::Up, 115.0, 130.0);
    browser.wait_until("the click", || browser.evaluate("seen.length") == "6");
    let expected = [
        "mousemove 20 20 370 290 0 0 0",
        "mousemove 25 18 375 288 5 -2 0",
        "mousedown 25 18 375 288 0 0 1",
        "mousemove 65 30 415 300 40 12 1",
        "mouseup 65 30 415 300 0 0 0",
        "click 65 30 415 300 0 0 0",
    ];
    expect("seen.join()", &expected.join(","));

    // What the first request to a site says about how the person got there.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/", server.local_addr().unwrap());
    let (send, requests) = mpsc::channel();
    thread::spawn(move || {
        for connection in server.incoming() {
            let mut connection = connection.unwrap();
            let lines = BufReader::new(&connection).lines().map(Result::unwrap);
            let request: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
            // Connections that are opened early may stay unused.
            if request.is_empty() {
                continue;
            }
            let answer = if request[0].starts_with("GET /moved ") {
                "HTTP/1.1 302 Found\r\nLocation: /typed\r\nContent-Length: 0\r\n"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 0\r\n"
            };
            write!(connection, "{answer}Connection: close\r\n\r\n").unwrap();
            let _ = send.send(request);
        }
    });
    let headers_of = |path: &str| {
        let start = format!("GET /{path} ");
        let found = RefCell::new(None);
        browser.wait_until(path, || {
            let mut all = requests.try_iter();
            *found.borrow_mut() = all.find(|request| request[0].starts_with(&start));
            found.borrow().is_some()
        });
        let request = found.take().unwrap();
        let header = |name: &str| {
            let mut fields = request.iter().filter_map(|line| line.split_once(": "));
            let field = fields.find(|(key, _)| key.eq_ignore_ascii_case(name));
            field.map_or("-", |(_, value)| value).to_owned()
        };
        [
            header("sec-fetch-site"),
            header("sec-fetch-user"),
            header("sec-fetch-mode"),
            header("upgrade-insecure-requests"),
        ]
        .join(" ")
    };
    let open = |path: &str| {
        browser
            .webview
            .load(Url::parse(&address).unwrap().join(path).unwrap())
    };
    open("moved");
    assert_eq!(headers_of("moved"), "none ?1 navigate 1");
    assert_eq!(headers_of("typed"), "none ?1 navigate 1");
    browser.wait_until("the page", || {
        browser.evaluate("location.pathname + document.readyState") == "/typedcomplete"
    });
    browser.evaluate("location.href = '/by-script'");
    assert_eq!(headers_of("by-script"), "same-origin - navigate 1");
}
