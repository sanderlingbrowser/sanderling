//! Checks how elements look after scripts have added and removed single style rules. All in one test,
//! because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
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
fn added_rules_count_like_those_from_the_start() {
    // The same as in src/engine.rs.
    stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            layout_css_container_queries_enabled: true,
            ..Default::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .build();
    wait_until(&servo, "the empty page it starts with", || {
        page.is_loaded.get()
    });
    page.is_loaded.set(false);
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/added_rules.html");
    webview.load(Url::from_file_path(file).unwrap());
    wait_until(&servo, "page load", || page.is_loaded.get());

    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    webview.evaluate_javascript("run(150)", move |value| {
        *slot.borrow_mut() = Some(value);
    });
    wait_until(&servo, "the changes", || result.borrow().is_some());
    let result = result.borrow_mut().take().unwrap();
    assert_eq!(result, Ok(JSValue::String("ok".into())));
}
