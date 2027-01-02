//! Sanderling: a script can read every rule in `cssRules`, also of kinds that have no interface of
//! their own. Which of those the style engine reads at all depends on its settings; those it does not
//! know are no rules for the page either. In a file of its own, because a process can have only one
//! Servo.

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

// Kinds of rules that have no interface, or only a part of one, and an ordinary rule. No comments in
// the script: line breaks get lost in such an address.
const PAGE: &str = r#"data:text/html,<!DOCTYPE html><title>loading</title>
<style>
@counter-style thumbs { system: cyclic; symbols: "x"; }
@font-feature-values Font { @styleset { nice: 1; } }
@page { margin: 1cm; }
@-moz-keyframes appear { to { opacity: 1; } }
@starting-style { body { opacity: 0; } }
div { color: red; }
</style>
<script>
function rules() {
    const sheet = document.styleSheets[0];
    const parts = [];
    for (const rule of sheet.cssRules)
        parts.push(rule.type + ":" + (rule.cssText.length > 0));
    const first = sheet.cssRules[0].cssText;
    return "ok|" + first.slice(0, 14) + "|" + parts.join(",");
}
</script>"#;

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
fn scripts_can_read_all_rules() {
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
    webview.load(Url::parse(PAGE).unwrap());
    wait_until(&servo, "page load", || page.is_loaded.get());

    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    webview.evaluate_javascript("rules()", move |value| {
        *slot.borrow_mut() = Some(value);
    });
    wait_until(&servo, "reading every rule", || result.borrow().is_some());
    let result = result.borrow_mut().take().unwrap();

    let Ok(JSValue::String(report)) = result else {
        panic!("reading cssRules threw or gave the wrong kind of value: {result:?}");
    };
    assert!(
        report.contains("14:true") && report.ends_with("1:true"),
        "{report}"
    );
    // Libraries write the prefix where they find `MozTransform`.
    assert!(report.contains("7:true"), "{report}");
    assert!(
        !report.contains(":false"),
        "a rule had an empty cssText: {report}"
    );
}
