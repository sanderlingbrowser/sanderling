//! Checks objects of a page that the collector finds together with others that they know. A wrong
//! order there writes to freed memory, which ends the process or shows in what is left. Also checks
//! small objects of a class that had large ones.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct Page {
    title: RefCell<Option<String>>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.title.replace(title);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

#[test]
fn pages_keep_their_memory_in_order() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    // As in src/browser.rs.
    let preferences = Preferences {
        dom_adoptedstylesheet_enabled: true,
        dom_webgl2_enabled: true,
        ..Preferences::default()
    };
    let servo = ServoBuilder::default().preferences(preferences).build();
    let run = |file| title_of(&servo, context.clone(), file);
    assert_eq!(
        run("collected.html"),
        "collected, NotAllowedError, accepted"
    );
    // Compiled code expects the properties of a small object in one piece.
    assert_eq!(run("much_room.html"), "done, 0 wrong");
}

/// The title of a page of tests/pages once it has a comma, which these pages write when they are done.
fn title_of(servo: &Servo, context: Rc<SoftwareRenderingContext>, file: &str) -> String {
    let page = Rc::new(Page::default());
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/pages")
        .join(file);
    let _webview = WebViewBuilder::new(servo, context)
        .delegate(page.clone())
        .url(Url::from_file_path(file).unwrap())
        .build();
    let start = Instant::now();
    loop {
        if let Some(title) = page.title.borrow().as_ref()
            && title.contains(',')
        {
            return title.clone();
        }
        assert!(start.elapsed() < TIMEOUT, "the page did not finish");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}
