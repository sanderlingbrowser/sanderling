//! Checks attributes, functions and objects that pages expect of a browser, see `web_features.html`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::engine;
use servo::{
    JSValue, LoadStatus, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(60);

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
fn pages_find_what_they_expect() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(engine::preferences(false))
        .build();
    let page = Rc::new(Page::default());
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/web_features.html");
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(Url::from_file_path(file).unwrap())
        .build();
    let ask = |script: &str| {
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        webview.evaluate_javascript(script, move |value| *slot.borrow_mut() = Some(value));
        wait_until(&servo, script, || result.borrow().is_some());
        let result = result.borrow_mut().take().unwrap();
        result
    };
    wait_until(&servo, "page load", || page.is_loaded.get());
    let deadline = Instant::now() + TIMEOUT;
    while ask("typeof answer") == Ok(JSValue::String("undefined".into())) {
        assert!(Instant::now() < deadline, "the page does not finish");
    }
    assert_eq!(ask("answer"), Ok(JSValue::String("ok".into())));
}
