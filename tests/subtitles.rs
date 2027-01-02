//! Subtitles of films, and a film in a small window. On Linux it needs FFmpeg's libraries, and does
//! nothing without them.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::small_window::{SmallWindowEvent, SmallWindowMessage};
use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, GenericCallback, InputEvent,
    MouseButton, MouseButtonAction, MouseButtonEvent, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(40);
const SIZE: u32 = 500;

/// Stands for the browser with its small window.
#[derive(Default)]
struct Page {
    events: RefCell<Option<GenericCallback<SmallWindowEvent>>>,
    /// The size of the last picture, and its first pixel.
    picture: Cell<Option<((u32, u32), [u8; 4])>>,
    is_paused: Cell<bool>,
    /// The button of the browser.
    offer: RefCell<Option<GenericCallback<()>>>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn handle_small_window(&self, _: WebView, _: u64, message: SmallWindowMessage) {
        match message {
            SmallWindowMessage::Open { size, is_paused, events } => {
                assert!(size.0 > 0 && size.1 > 0);
                events.send(SmallWindowEvent::Resized((160, 90), (160, 90))).unwrap();
                self.is_paused.set(is_paused);
                *self.events.borrow_mut() = Some(events);
            }
            SmallWindowMessage::Picture(picture) => {
                let first = picture.pixels[..4].try_into().unwrap();
                self.picture.set(Some(((picture.width, picture.height), first)));
                self.tell(SmallWindowEvent::Shown);
            }
            SmallWindowMessage::Paused(is_paused) => self.is_paused.set(is_paused),
            SmallWindowMessage::Close => *self.events.borrow_mut() = None,
            SmallWindowMessage::Offer(offer) => *self.offer.borrow_mut() = Some(offer),
            SmallWindowMessage::Withdraw => *self.offer.borrow_mut() = None,
        }
    }
}

impl Page {
    fn tell(&self, event: SmallWindowEvent) {
        self.events.borrow().as_ref().unwrap().send(event).unwrap();
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    context: Rc<SoftwareRenderingContext>,
}

impl Browser {
    fn wait_until(&self, what: &str, mut is_done: impl FnMut(&Self) -> bool) {
        let start = Instant::now();
        while !is_done(self) {
            let title = self.webview.page_title().unwrap_or_default();
            assert!(!title.starts_with("failed"), "{what}: {title}");
            assert!(start.elapsed() < TIMEOUT, "{what}: still {title}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait(&self, title: &str) {
        self.wait_until(title, |browser| browser.webview.page_title().as_deref() == Some(title));
    }

    fn run(&self, name: &str) {
        self.webview.evaluate_javascript("document.title = 'running'", |_| {});
        self.wait("running");
        self.webview.evaluate_javascript(format!("run({name})"), |_| {});
        self.wait_until(name, |browser| browser.webview.page_title().as_deref() == Some("done"));
    }

    /// How many pixels of the film are like this.
    fn count(&self, is_it: impl Fn([u8; 4]) -> bool) -> usize {
        self.webview.paint();
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(400, 400),
        );
        let picture = self.context.read_to_image(area).unwrap();
        picture.pixels().filter(|pixel| is_it(pixel.0)).count()
    }
}

#[test]
fn subtitles_and_small_window() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .url(serve())
        .build();
    let browser = Browser { servo, webview, context };
    browser.wait("ready");
    if !sanderling_media::Type::parse("video/mp4; codecs=avc1.64001e").can_append() {
        println!("There are no codecs here");
        return;
    }

    browser.run("subtitles");
    // The style in the file colors only these letters. The film is above the lower edge, which is
    // black under the subtitles.
    let is_sign = |[red, green, blue, _]: [u8; 4]| red > 240 && green < 15 && blue > 240;
    browser.wait_until("colored subtitles", |browser| {
        browser.count(is_sign) > 1000
    });
    browser.run("later");

    browser.run("smallWindow");
    browser.webview.evaluate_javascript("document.title = 'ready'", |_| {});
    browser.wait("ready");
    let point = DevicePoint::new(100., 450.).into();
    for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
        let press = MouseButtonEvent::new(action, MouseButton::Primary, point);
        browser.webview.notify_input_event(InputEvent::MouseButton(press));
    }
    browser.wait("done");
    assert!(page.is_paused.get());
    // The film stands still, and is red there.
    browser.wait_until("a picture", |_| page.picture.get().is_some());
    let (size, _) = page.picture.take().unwrap();
    assert_eq!(size, (160, 90));
    page.tell(SmallWindowEvent::PlayOrPause);
    browser.wait_until("more pictures", |_| page.picture.get().is_some() && !page.is_paused.get());
    page.tell(SmallWindowEvent::Closed(false));
    browser.run("closed");
    assert!(page.events.borrow().is_none());

    // Silent films and such that stand still get no button.
    assert!(page.offer.borrow().is_none());
    browser.webview.evaluate_javascript("video.controls = true; video.play()", |_| {});
    browser.wait_until("a button", |_| page.offer.borrow().is_some());
    page.offer.borrow().as_ref().unwrap().send(()).unwrap();
    browser.wait_until("the small window", |_| page.events.borrow().is_some());
    page.offer.borrow().as_ref().unwrap().send(()).unwrap();
    browser.wait_until("none again", |_| page.events.borrow().is_none());
    browser.webview.evaluate_javascript("video.pause()", |_| {});
    browser.wait_until("no button", |_| page.offer.borrow().is_none());
}

/// The page and its film, without parts of files.
fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/subtitles.html", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            thread::spawn(move || answer(stream.unwrap()));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let asked = lines.next().unwrap_or(Ok(String::new()))?;
    while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
    let (kind, body) = if asked.contains("/index-first.mp4") {
        ("video/mp4", &include_bytes!("../media/tests/files/index-first.mp4")[..])
    } else {
        ("text/html", &include_bytes!("pages/subtitles.html")[..])
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}
