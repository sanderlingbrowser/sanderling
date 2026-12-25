//! Checks that drawings in a page (inline SVG) have the colours that the page's styles give them.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate};
use url::Url;
use winit::dpi::PhysicalSize;

const COLORS: [[u8; 3]; 8] = [
    [255, 0, 255],
    [0, 170, 0],
    [0, 170, 0],
    [0, 0, 255],
    [128, 0, 128],
    [0, 128, 128],
    // From a style that the page changes later.
    [255, 165, 0],
    // Not displayed.
    [255, 255, 255],
];

#[derive(Default)]
struct Page {
    is_changed: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.is_changed.set(title.as_deref() == Some("changed"));
    }
}

#[test]
fn icons_have_the_colors_of_the_page() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/icons.html");
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 100)).unwrap());
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(Url::from_file_path(file).unwrap())
        .build();
    let deadline = Instant::now() + Duration::from_secs(20);
    let wait_until = |done: &dyn Fn() -> bool| {
        while !done() {
            assert!(Instant::now() < deadline, "timed out");
            servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    };
    wait_until(&|| page.is_changed.get());

    // The drawing for a new style comes a moment after it.
    loop {
        let picture = Rc::new(RefCell::new(None));
        let result = picture.clone();
        webview.take_screenshot(None, move |picture| *result.borrow_mut() = Some(picture));
        wait_until(&|| picture.borrow().is_some());
        let picture = picture.borrow_mut().take().unwrap().unwrap();
        let colors: [[u8; 3]; 8] = std::array::from_fn(|index| {
            let pixel = picture.get_pixel(index as u32 * 20 + 10, 10);
            [pixel[0], pixel[1], pixel[2]]
        });
        if colors == COLORS {
            break;
        }
        assert!(Instant::now() < deadline, "{colors:?}");
    }
}
