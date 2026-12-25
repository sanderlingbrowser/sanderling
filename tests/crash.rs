//! Checks that an error in the engine costs the browser one tab, and not all of them, and what is
//! noted about it. All in one test, because a process can have only one Servo.

use std::cell::Cell;
use std::fs;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use sanderling::crashes;
use script_bindings::reflector::Reflector;
use servo::{
    EventLoopWaker, LoadStatus, Opts, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// The error happens in a mutation observer, as in the crash that this is about: `console.log`
/// calls `FailingWaker` there. There are elements in the page and outside, which are cleaned up
/// when its thread ends.
const FAILING: &str = "<!DOCTYPE html><title>secret</title><p id='a'>secret</p><script>
    window.kept = [];
    for (let i = 0; i < 100; i++) {
        const made = document.createElement('div');
        made.innerHTML = '<div>secret</div>';
        kept.push(made);
        if (i % 2) document.body.append(made);
    }
    const target = document.getElementById('a');
    new MutationObserver(() => { for (let i = 0; i < 100; i++) console.log('secret') }).observe(target, { attributes: true });
</script>";

/// Makes the thread of a page fail when it tells the browser something for the given time from now.
/// 0 is never.
#[derive(Clone, Default)]
struct FailingWaker(Arc<AtomicUsize>);

impl EventLoopWaker for FailingWaker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        let is_page = thread::current()
            .name()
            .is_some_and(|name| name.starts_with("Script#"));
        if is_page && self.0.load(Ordering::Relaxed) > 0 {
            assert!(self.0.fetch_sub(1, Ordering::Relaxed) > 1, "a test");
        }
    }
}

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
    crashes: Cell<usize>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_crashed(&self, _: WebView, _: String, _: Option<String>) {
        self.crashes.set(self.crashes.get() + 1);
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

fn address(page: &str) -> Url {
    Url::parse(&format!("data:text/html,{page}")).unwrap()
}

#[test]
fn error_costs_one_tab() {
    if std::env::var_os("SANDERLING_CONTENT_PROGRAM").is_some() {
        // `FailingWaker` works only in this process. `tests/processes.rs` ends a whole one.
        return;
    }
    let folder = std::env::temp_dir().join(format!("sanderling-crash-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join(crashes::FILE);
    crashes::note_in(file.clone());

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let waker = FailingWaker::default();
    let servo = ServoBuilder::default()
        .opts(Opts {
            hard_fail: false,
            ..Opts::default()
        })
        .event_loop_waker(waker.clone_box())
        .build();
    servo.setup_logging();
    let open = |page: &Rc<Page>| {
        let webview = WebViewBuilder::new(&servo, context.clone())
            .delegate(page.clone())
            .build();
        wait_until(&servo, "the empty page", || page.is_loaded.take());
        webview
    };

    let other = Rc::new(Page::default());
    let other_tab = open(&other);
    let failing = Rc::new(Page::default());
    let failing_tab = open(&failing);
    failing_tab.load(address(FAILING));
    wait_until(&servo, "the page", || failing.is_loaded.get());
    // Only the observer has that much to say.
    waker.0.store(50, Ordering::Relaxed);
    failing_tab.evaluate_javascript("target.className = 'b'", |_| ());
    wait_until(&servo, "the crash", || failing.crashes.get() > 0);
    // The browser closes a tab's page when it hears about it.
    drop(failing_tab);

    other_tab.load(address("<title>works</title>"));
    wait_until(&servo, "a page in the other tab", || {
        other_tab.page_title().as_deref() == Some("works")
    });
    let new = Rc::new(Page::default());
    let new_tab = open(&new);
    new_tab.load(address("<title>works too</title>"));
    wait_until(&servo, "a page in a new tab", || {
        new_tab.page_title().as_deref() == Some("works too")
    });
    assert_eq!(failing.crashes.get(), 1);
    assert_eq!((other.crashes.get(), new.crashes.get()), (0, 0));

    let noted = fs::read_to_string(&file).unwrap();
    fs::remove_dir_all(&folder).unwrap();
    assert_eq!(noted.lines().count(), 1, "{noted}");
    assert!(noted.contains("crash.rs:"), "{noted}");
    assert!(noted.contains(env!("CARGO_PKG_VERSION")), "{noted}");
    for secret in ["secret", "data:", "html"] {
        assert!(!noted.contains(secret), "{noted}");
    }
}

/// After such an error, the last garbage collection of the page's thread came upon an element that
/// had no JavaScript object, and reading its address, 0, ended the whole browser.
#[test]
fn element_without_an_object() {
    Reflector::<()>::new().drop_memory(&0);
}
