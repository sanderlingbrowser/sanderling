//! Checks pictures of `createImageBitmap()`, whose pixels go away while nobody uses them. The page
//! has the checks. Needs the feature `webgl`.
#![cfg(feature = "webgl")]

use std::cell::Cell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    LoadStatus, Preferences, RenderingContext, ServoBuilder, SoftwareRenderingContext, WebView,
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

#[test]
fn pictures_come_back() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            dom_webgl2_enabled: true,
            ..Default::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pages/bitmaps.html");
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(Url::from_file_path(file).unwrap())
        .build();
    let deadline = Instant::now() + TIMEOUT;
    let title = loop {
        assert!(Instant::now() < deadline, "timed out");
        servo.spin_event_loop();
        match webview.page_title() {
            Some(title) if title != "Bitmaps" && page.is_loaded.get() => break title,
            _ => thread::sleep(Duration::from_millis(1)),
        }
    };
    // Drivers on Windows may not be able to do this, as in virtual machines.
    if cfg!(windows) && title.contains("null") {
        return;
    }
    assert_eq!(title, "all right");
}
