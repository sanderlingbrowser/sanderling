//! Checks that elements look right while they fade, which the painter does without a new display
//! list. All in one test, because a process can have only one Servo.

use std::cell::Cell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, LoadStatus, Preferences, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 400;

/// Black squares on white: an element, its `::before`, one inside another that fades, and one that
/// fades on its own from white to black within a second and stays black.
const PAGE: &str = "<!DOCTYPE html><style>
    body { margin: 0; height: 5000px }
    div, .before::before { position: absolute; width: 100px; height: 100px; background: black }
    .before { background: none; left: 100px }
    .before::before { content: ''; opacity: var(--before, 1) }
    #outer { left: 200px } #inner { opacity: .5 }
    #alone { left: 300px; opacity: 0 }
    .start { animation: appear 1s linear forwards }
    @keyframes appear { to { opacity: 1 } }
    </style><div id=element></div><div id=before class=before></div>
    <div id=far style='top: 3000px'></div>
    <div id=outer style='background: none'><div id=inner></div></div><div id=alone></div>";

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

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
    context: Rc<SoftwareRenderingContext>,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.turn();
        }
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    /// The red part of the colour in the middle of each of the four squares.
    fn colors(&self) -> [u8; 4] {
        let size = SIZE as i32;
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(size, size),
        );
        let image = self.context.read_to_image(area).unwrap();
        [50, 150, 250, 350].map(|x| image.get_pixel(x, 50)[0])
    }

    fn check(&self, script: &str, expected: [u8; 4]) {
        self.webview.evaluate_javascript(script, |_| {});
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let colors = self.colors();
            let is_right = colors
                .iter()
                .zip(expected)
                .all(|(color, expected)| color.abs_diff(expected) <= 2);
            if is_right {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{colors:?} instead of {expected:?} after {script}"
            );
            self.turn();
        }
        // It stays like that.
        for _ in 0..50 {
            self.turn();
        }
        for (color, expected) in self.colors().iter().zip(expected) {
            assert!(color.abs_diff(expected) <= 2, "{script}");
        }
    }
}

#[test]
fn fading_elements_look_right() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences::default())
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .build();
    let browser = Browser {
        servo,
        webview,
        page,
        context,
    };
    browser.wait_until("the empty page it starts with", || {
        browser.page.is_loaded.get()
    });
    browser.page.is_loaded.set(false);
    let url = format!("data:text/html,{}", PAGE.replace('#', "%23"));
    browser.webview.load(Url::parse(&url).unwrap());
    browser.wait_until("page load", || browser.page.is_loaded.get());

    browser.check("", [0, 0, 128, 255]);
    // Again and again, as only the first change needs a display list. Also through 0 and 1.
    for (opacity, color) in [
        (0.8, 51),
        (0.6, 102),
        (0.0, 255),
        (0.4, 153),
        (1.0, 0),
        (0.2, 204),
    ] {
        browser.check(
            &format!("element.style.opacity = {opacity}"),
            [color, 0, 128, 255],
        );
    }
    for (opacity, color) in [(0.8, 51), (0.6, 102), (0.4, 153)] {
        browser.check(
            &format!("before.style.setProperty('--before', {opacity})"),
            [204, color, 128, 255],
        );
    }
    // An element with an element inside it that fades as well.
    browser.check("outer.style.opacity = 0.8", [204, 153, 153, 255]);
    browser.check("outer.style.opacity = 0.5", [204, 153, 191, 255]);
    browser.check(
        "outer.style.opacity = 0.8; inner.style.opacity = 1",
        [204, 153, 51, 255],
    );
    // With another change at the same time, and with one that comes later.
    browser.check(
        "element.style.opacity = 0.6; element.style.background = 'white'",
        [255, 153, 51, 255],
    );
    browser.check("element.style.opacity = 0.4", [255, 153, 51, 255]);
    browser.check("element.style.background = 'black'", [153, 153, 51, 255]);
    // A layout that is not for painting takes the change first.
    browser.check(
        "element.style.opacity = 0.2; element.offsetTop",
        [204, 153, 51, 255],
    );
    browser.check("alone.className = 'start'", [204, 153, 51, 0]);
    browser.check("before.remove()", [204, 255, 51, 0]);
    // What fades out of sight is right once it is scrolled to.
    for opacity in [0.8, 0.6, 0.4] {
        browser.check(&format!("far.style.opacity = {opacity}"), [204, 255, 51, 0]);
    }
    browser.check("scrollTo(0, 3000)", [153, 255, 255, 255]);
    browser.check("far.style.opacity = 0.2", [204, 255, 255, 255]);
}
