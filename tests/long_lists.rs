//! Checks that a list with very much to scroll never shows an empty place, as only what is near the
//! shown part is painted. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, LoadStatus,
    Modifiers, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate, WheelDelta, WheelEvent, WheelMode,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);
/// The height of a row, and the width of a part of the wide list.
const STEP: i32 = 20;
const LIST_HEIGHT: i32 = 300;

struct Page {
    context: Rc<SoftwareRenderingContext>,
    is_loaded: Cell<bool>,
    /// Whether the pictures are looked at.
    is_checking: Cell<bool>,
    /// The first row that could be seen in each picture, from when the test begins.
    rows: RefCell<Vec<i32>>,
    /// What was wrong in a picture.
    faults: RefCell<Vec<String>>,
}

/// Which row has this colour.
fn row_of([red, green, blue, _]: [u8; 4]) -> Option<i32> {
    // Clips and filters may round.
    (blue.abs_diff(128) <= 1).then_some(red as i32 + 256 * green as i32)
}

impl Page {
    /// Checks a line of the picture, in which the rows have to follow each other.
    fn check(&self, what: &str, places: impl Iterator<Item = (u32, u32)>) -> Option<i32> {
        let window = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(400, 400),
        );
        let picture = self.context.read_to_image(window).unwrap();
        let rows: Vec<_> = places
            .map(|(x, y)| row_of(picture.get_pixel(x, y).0))
            .collect();
        let first = rows[0];
        let is_right = first.is_some()
            && rows
                .windows(2)
                .all(|two| two[0].zip(two[1]).is_some_and(|(a, b)| b == a + 1));
        if !is_right {
            self.faults.borrow_mut().push(format!("{what}: {rows:?}"));
        }
        first
    }
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        if !self.is_checking.get() {
            return;
        }
        let half = STEP / 2;
        // In the nested list only its own height, so that all rows are of one list.
        let down = (half..LIST_HEIGHT - 100).step_by(STEP as usize);
        if let Some(row) = self.check("list", down.map(|y| (100, y as u32))) {
            self.rows.borrow_mut().push(row);
        }
        let across = (half..400).step_by(STEP as usize);
        self.check("wide list", across.map(|x| (x as u32, 330)));
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.turn();
        }
    }

    fn wait(&self, duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            self.turn();
        }
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    /// Runs a script that gives a promise. The page's title says how it ended.
    fn run(&self, script: &str) {
        self.webview.evaluate_javascript(
            format!("document.title = ''; {script}.then((end) => document.title = end); 'ok'"),
            |started| assert_eq!(started, Ok(JSValue::String("ok".into()))),
        );
        let title = || self.webview.page_title().unwrap_or_default();
        self.wait_until(script, || !title().is_empty());
        assert_eq!(title(), "ok", "{script}");
        self.wait(Duration::from_millis(300));
        self.assert_nothing_is_missing(script);
    }

    fn assert_nothing_is_missing(&self, when: &str) {
        let faults = self.page.faults.borrow();
        assert!(faults.is_empty(), "{when}: {faults:#?}");
    }

    fn turn_wheel(&self, y: f64) {
        let delta = WheelDelta {
            x: 0.0,
            y,
            z: 0.0,
            mode: WheelMode::DeltaPixel,
        };
        self.webview
            .notify_input_event(InputEvent::Wheel(WheelEvent::new(
                delta,
                DevicePoint::new(100.0, 100.0).into(),
                Modifiers::empty(),
            )));
    }

    /// None until there is a picture, which can take a while on a slow machine.
    fn last_row(&self) -> Option<i32> {
        self.page.rows.borrow().last().copied()
    }
}

#[test]
fn long_lists_never_show_an_empty_place() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page {
        context: context.clone(),
        is_loaded: Default::default(),
        is_checking: Default::default(),
        rows: Default::default(),
        faults: Default::default(),
    });
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .build();
    let browser = Browser {
        servo,
        webview,
        page,
    };
    browser.wait_until("the empty page it starts with", || {
        browser.page.is_loaded.get()
    });
    browser.wait(Duration::from_millis(300));
    browser.page.is_loaded.set(false);
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/long_lists.html");
    browser.webview.load(Url::from_file_path(file).unwrap());
    browser.wait_until("page load", || browser.page.is_loaded.get());
    browser.wait(Duration::from_millis(500));
    browser.page.is_checking.set(true);

    browser.run("jump()");
    browser.wait_until("the last jump", || browser.last_row() == Some(1));

    // The painter scrolls by itself here. In all it is far more than what was painted at first.
    for _ in 0..200 {
        browser.turn_wheel(-100.0);
        browser.wait(Duration::from_millis(8));
    }
    browser.wait_until("the wheel", || browser.last_row() == Some(1001));
    for _ in 0..200 {
        browser.turn_wheel(100.0);
        browser.wait(Duration::from_millis(8));
    }
    browser.wait_until("the wheel back", || browser.last_row() == Some(1));
    browser.assert_nothing_is_missing("the wheel");

    browser.run("grow()");
    browser.wait_until("the end", || {
        browser.last_row() == Some(5060 - LIST_HEIGHT / STEP)
    });

    browser.page.is_checking.set(false);
    browser.run("nest()");
    browser.page.is_checking.set(true);
    browser.run("jumpInBoth()");
    browser.wait_until("the last jump in both", || browser.last_row() == Some(0));
    browser.assert_nothing_is_missing("the end");
}
