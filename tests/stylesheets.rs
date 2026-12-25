//! Checks that styles follow changes of stylesheets, as not every element gets new styles then. All
//! in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, LoadStatus, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

fn wait_until(servo: &Servo, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn styles_follow_changes_of_stylesheets() {
    // The same as in src/browser.rs.
    stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .build();
    wait_until(&servo, "the empty page it starts with", || {
        page.is_loaded.get()
    });
    page.is_loaded.set(false);
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stylesheets.html");
    webview.load(Url::from_file_path(file).unwrap());
    wait_until(&servo, "page load", || page.is_loaded.get());

    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    webview.evaluate_javascript("run(25, 40)", move |value| {
        *slot.borrow_mut() = Some(value);
    });
    wait_until(&servo, "the changes", || result.borrow().is_some());
    let result = result.borrow_mut().take().unwrap();
    assert_eq!(result, Ok(JSValue::String("ok".into())));

    webview.evaluate_javascript("void checkKeyframes()", |_| ());
    wait_until(&servo, "the animations", || {
        webview.page_title().is_some_and(|title| !title.is_empty())
    });
    assert_eq!(webview.page_title().as_deref(), Some("1,0.5,0.25,0.5"));
}
