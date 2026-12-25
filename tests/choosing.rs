//! What a page gets when the user chooses files or a colour, signs in to a server, looks for
//! words or prints. One test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    AuthenticationRequest, DevicePoint, EmbedderControl, InputEvent, JSValue, LoadStatus,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, RgbColor, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const FIND: &str = include_str!("../src/browser/find.js");

const INPUTS: &str = r##"<body style="margin: 0"><style>input { display: block; width: 200px; height: 50px }</style>
<input type="file" id="file" required><input type="color" id="color" value="#102030">
<script>
  const events = [];
  for (const name of ["input", "change"]) {
    addEventListener(name, (event) => events.push(`${name} ${event.target.id}`));
  }
</script>"##;

const WORDS: &str = r#"<p>One <b>Nee</b>dle, and a
  needle   here</p><p>nee</p><p>dle</p><p style="display: none">needle</p><script>"needle"</script>
<p style="margin-top: 3000px">The last NEEDLE (a+b)</p>"#;

const PAPER: &str = r#"<style>p { width: 10px; break-inside: avoid }
@media print { p { width: 20px; page-break-before: always } }</style><p>"#;

#[derive(Default)]
struct Page {
    file: PathBuf,
    is_loaded: Cell<bool>,
    is_painted: Cell<bool>,
    /// The answers to the server, the last one first. None refuses.
    passwords: RefCell<Vec<Option<&'static str>>>,
    asked: Cell<usize>,
    prints: Cell<usize>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        self.is_painted.set(self.is_loaded.get());
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn show_embedder_control(&self, _: WebView, control: EmbedderControl) {
        match control {
            EmbedderControl::FilePicker(mut picker) => {
                picker.select(std::slice::from_ref(&self.file));
                picker.submit();
            }
            EmbedderControl::ColorPicker(mut picker) => {
                assert_eq!(picker.current_color().map(|color| color.blue), Some(0x30));
                picker.select(Some(RgbColor {
                    red: 255,
                    green: 0,
                    blue: 16,
                }));
                picker.submit();
            }
            _ => {}
        }
    }

    fn notify_print_requested(&self, _: WebView) {
        self.prints.set(self.prints.get() + 1);
    }

    fn request_authentication(&self, _: WebView, request: AuthenticationRequest) {
        self.asked.set(self.asked.get() + 1);
        if let Some(Some(password)) = self.passwords.borrow_mut().pop() {
            request.authenticate("bob".into(), password.into());
        }
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
}

impl Browser {
    fn wait_until(&self, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn open(&self, url: Url) {
        self.page.is_loaded.set(false);
        self.webview.load(url);
        self.wait_until(|| self.page.is_loaded.get());
    }

    fn evaluate(&self, script: &str) -> JSValue {
        let answer = Rc::new(RefCell::new(None));
        let slot = answer.clone();
        self.webview.evaluate_javascript(script, move |result| {
            *slot.borrow_mut() = Some(result);
        });
        self.wait_until(|| answer.borrow().is_some());
        answer.take().unwrap().unwrap()
    }

    fn text(&self, script: &str) -> String {
        match self.evaluate(&format!("String({script})")) {
            JSValue::String(text) => text,
            other => panic!("{other:?}"),
        }
    }

    fn wait_for(&self, script: &str, wanted: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let text = self.text(script);
            if text == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "{script} is {text}");
        }
    }

    fn click(&self, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point)));
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
            self.webview
                .notify_input_event(InputEvent::MouseButton(event));
        }
    }

    fn find(&self, words: &str, action: &str) -> String {
        self.text(&format!("({FIND})({words:?}, {action:?})"))
    }
}

/// Answers with `Welcome` to bob with the password `right`.
fn answer(stream: TcpStream) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            if reader.read_line(&mut request).unwrap_or(0) == 0 {
                return;
            }
        }
        // bob:right in base64.
        let is_bob = request.contains("Ym9iOnJpZ2h0");
        let (status, body) = if is_bob {
            ("200 OK", "Welcome")
        } else {
            (
                "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"",
                "No",
            )
        };
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if reader.get_mut().write_all(answer.as_bytes()).is_err() {
            return;
        }
    }
}

fn html(text: &str) -> Url {
    let mut url = Url::parse("data:text/html,").unwrap();
    let text: String = url::form_urlencoded::byte_serialize(text.as_bytes()).collect();
    url.set_path(&format!("text/html,{}", text.replace('+', "%20")));
    url
}

#[test]
fn choosing() {
    let file = std::env::temp_dir().join(format!("sanderling-chosen-{}.txt", std::process::id()));
    std::fs::write(&file, "hello").unwrap();
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page {
        file: file.clone(),
        ..Page::default()
    });
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .url(html(INPUTS))
        .build();
    webview.show();
    let browser = Browser {
        servo,
        webview,
        page,
    };
    let page = &browser.page;
    browser.wait_until(|| page.is_loaded.get());
    // A click finds only what has been painted.
    browser.webview.evaluate_javascript("document.body.style.color = 'navy'", |_| {});
    browser.wait_until(|| page.is_painted.get());

    assert_eq!(browser.text("file.validity.valueMissing"), "true");
    browser.click(20.0, 20.0);
    browser.wait_for("events", "input file,change file");
    assert_eq!(browser.text("file.files[0].size"), "5");
    assert_eq!(browser.text("file.validity.valueMissing"), "false");
    browser.evaluate("file.files[0].text().then((text) => window.contents = text); 0");
    browser.wait_for("window.contents", "hello");
    std::fs::remove_file(file).unwrap();

    browser.evaluate("events.length = 0");
    browser.click(20.0, 70.0);
    browser.wait_for("events", "input color,change color");
    assert_eq!(browser.text("color.value"), "#ff0010");

    // Words that go over elements and lines, but not over paragraphs, and none that are hidden.
    browser.open(html(WORDS));
    assert_eq!(browser.find("needle", "new"), "1,3");
    assert_eq!(browser.find("needle", "next"), "2,3");
    assert_eq!(browser.text("scrollY"), "0");
    assert_eq!(browser.find("needle", "next"), "3,3");
    assert_ne!(browser.text("scrollY"), "0");
    assert_eq!(browser.find("needle", "next"), "1,3");
    assert_eq!(browser.find("needle", "previous"), "3,3");
    // What is typed next goes on from there.
    assert_eq!(browser.find("needle (a+b", "new"), "1,1");
    assert_eq!(browser.find("nothing", "new"), "0,0");
    assert_eq!(browser.find("needle here", "new"), "1,1");
    assert_eq!(
        browser.text("document.documentElement.childElementCount"),
        "3"
    );
    browser.find("", "close");
    assert_eq!(
        browser.text("document.documentElement.childElementCount"),
        "2"
    );
    assert_eq!(
        browser.text("getSelection().toString().startsWith('needle')"),
        "true"
    );

    // Only a page for paper gets the styles for print.
    let style = "(({ width, breakBefore, breakInside }) => [width, breakBefore, breakInside, \
                 matchMedia('print').matches])(getComputedStyle(document.querySelector('p')))";
    browser.open(html(PAPER));
    assert_eq!(browser.text(style), "10px,auto,avoid,false");
    browser.evaluate("window.print(); 0");
    browser.wait_until(|| page.prints.get() == 1);
    let paper = Browser {
        servo: browser.servo.clone(),
        webview: WebViewBuilder::new(&browser.servo, context)
            .delegate(page.clone())
            .url(html(PAPER))
            .for_paper()
            .build(),
        page: page.clone(),
    };
    page.is_loaded.set(false);
    paper.wait_until(|| page.is_loaded.get());
    assert_eq!(paper.text(style), "20px,page,avoid,true");
    drop(paper);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(|| answer(stream));
        }
    });
    let body = "document.body.textContent";
    // No answer shows what the server says.
    browser.open(site.clone());
    assert_eq!((browser.text(body).as_str(), page.asked.get()), ("No", 1));
    *page.passwords.borrow_mut() = vec![Some("right"), Some("wrong")];
    browser.open(site.join("a").unwrap());
    assert_eq!(
        (browser.text(body).as_str(), page.asked.get()),
        ("Welcome", 3)
    );
    // The page does not learn the password, and is not asked for it again.
    assert_eq!(
        browser.text("location.pathname + document.URL.includes('right')"),
        "/afalse"
    );
    browser.open(site.join("b").unwrap());
    assert_eq!(
        (browser.text(body).as_str(), page.asked.get()),
        ("Welcome", 3)
    );
}
