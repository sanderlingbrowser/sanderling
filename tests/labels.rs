//! Clicks on the label of a text field. One test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, LoadStatus, MouseButton,
    MouseButtonAction, MouseButtonEvent, MouseMoveEvent, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

struct Page {
    context: Rc<SoftwareRenderingContext>,
    is_loaded: Cell<bool>,
    is_shown: Cell<bool>,
    /// Whether the caret is in the title of the post.
    has_caret: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        let window = DeviceIntRect::from_size(DeviceIntSize::new(400, 400));
        let picture = self.context.read_to_image(window).unwrap();
        self.is_shown
            .set(picture.get_pixel(10, 370).0 == [0, 255, 0, 255]);
        let is_dark = |x| picture.get_pixel(x, 42).0[0] < 128;
        self.has_caret.set((14..20).any(is_dark));
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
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

    fn text(&self, script: &str) -> String {
        let answer = Rc::new(RefCell::new(None));
        let slot = answer.clone();
        let script = format!("String({script})");
        self.webview.evaluate_javascript(script, move |result| {
            *slot.borrow_mut() = Some(result);
        });
        self.wait_until(|| answer.borrow().is_some());
        match answer.take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{other:?}"),
        }
    }

    fn move_to(&self, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point)));
    }

    fn button(&self, action: MouseButtonAction, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
        self.webview
            .notify_input_event(InputEvent::MouseButton(event));
    }

    /// Presses the mouse at one place and lets go at another, with nothing in focus before. Returns
    /// what has the focus after the click.
    fn drag(&self, from: (f32, f32), to: (f32, f32)) -> String {
        self.text("(document.activeElement.blur(), window.seen = false, 0)");
        self.text("addEventListener('click', () => setTimeout(() => seen = true), { once: true })");
        self.move_to(from.0, from.1);
        self.button(MouseButtonAction::Down, from.0, from.1);
        self.move_to(to.0, to.1);
        self.button(MouseButtonAction::Up, to.0, to.1);
        self.wait_until(|| self.text("seen") == "true");
        self.text("focused()")
    }

    fn click(&self, x: f32, y: f32) -> String {
        self.drag((x, y), (x, y))
    }
}

#[test]
fn labels() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page {
        context: context.clone(),
        is_loaded: Cell::new(false),
        is_shown: Cell::new(false),
        has_caret: Cell::new(false),
    });
    let mut url = Url::parse("data:text/html,").unwrap();
    let text: String =
        url::form_urlencoded::byte_serialize(include_bytes!("labels.html")).collect();
    url.set_path(&format!("text/html,{}", text.replace('+', "%20")));
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(url)
        .build();
    webview.show();
    let browser = Browser { servo, webview };
    browser.wait_until(|| page.is_loaded.get());
    browser.wait_until(|| page.is_shown.get());

    // Reddit's title: the word "Title", the empty space beside it, and the field itself.
    assert_eq!(browser.click(25.0, 25.0), "innerTextArea");
    assert_eq!(browser.click(200.0, 10.0), "innerTextArea");
    assert_eq!(browser.click(100.0, 42.0), "innerTextArea");

    // The caret blinks there, and goes with the focus.
    browser.wait_until(|| page.has_caret.get());
    assert_eq!(browser.click(20.0, 60.0), "far");
    // On a slow machine a picture from before the click can still be on its way.
    let is_drawn = Rc::new(Cell::new(false));
    let slot = is_drawn.clone();
    browser.webview.take_screenshot(None, move |_| slot.set(true));
    browser.wait_until(|| is_drawn.get());
    let end = Instant::now() + Duration::from_millis(1500);
    browser.wait_until(|| !page.has_caret.get());
    browser.wait_until(|| {
        assert!(!page.has_caret.get(), "a caret without the focus");
        Instant::now() >= end
    });

    // A field that the label only names, and a click by a script.
    assert_eq!(browser.click(20.0, 60.0), "far");
    browser.text("(document.activeElement.blur(), named.click(), 0)");
    assert_eq!(browser.text("focused()"), "far");

    // The second field of a label keeps its click, and the first one hears of its own only once.
    assert_eq!(browser.click(200.0, 110.0), "second");
    assert_eq!(browser.text("[clicks, doubled]"), "1,0");
    assert_eq!(browser.click(75.0, 110.0), "first");
    assert_eq!(browser.text("[clicks, doubled]"), "1,1");
    assert_eq!(browser.click(20.0, 110.0), "first");

    // Fields that are switched off, and pages that want no such thing.
    assert_eq!(browser.click(20.0, 160.0), "body");
    assert_eq!(browser.click(20.0, 210.0), "body");

    // Whoever selects the words of a label wants to copy them.
    assert_eq!(browser.drag((5.0, 60.0), (80.0, 60.0)), "body");
    assert_ne!(browser.text("getSelection()"), "");
}
