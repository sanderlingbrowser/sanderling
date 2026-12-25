//! Checks that elements are in the right place when they move with `transform`, which the painter
//! does without a new display list. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, JSValue, LoadStatus, Preferences,
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 400;

/// Black boxes on white, one in each quarter of the window. The second has a box inside that moves
/// on its own, the third is in a list that scrolls, and the last moves with an animation.
const PAGE: &str = "<!DOCTYPE html><style>
    body { margin: 0; height: 5000px }
    div { position: absolute; width: 50px; height: 50px }
    .black { background: black }
    #outer { left: 100px } #inner { left: 0 }
    #list { left: 200px; width: 100px; height: 100px; overflow: auto }
    #last { left: 300px }
    .start { animation: move .5s linear forwards }
    @keyframes move { to { transform: translateX(50px) } }
    </style><div id=element class=black></div>
    <div id=outer><div id=inner class=black></div></div>
    <div id=list><div id=entry class=black></div></div><div id=last class=black></div>";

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

    /// Whether it is black in eight places: the left and the right half of each quarter.
    fn places(&self) -> String {
        let size = SIZE as i32;
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(size, size),
        );
        let image = self.context.read_to_image(area).unwrap();
        let is_black = |place: u32| image.get_pixel(place * 50 + 25, 25)[0] < 128;
        (0..8)
            .map(|place| if is_black(place) { '#' } else { '.' })
            .collect()
    }

    fn evaluate(&self, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let sink = result.clone();
        self.webview
            .evaluate_javascript(script, move |value| *sink.borrow_mut() = Some(value));
        self.wait_until(script, || result.borrow().is_some());
        result.take().unwrap().unwrap()
    }

    fn check(&self, script: &str, expected: &str) {
        self.webview.evaluate_javascript(script, |_| {});
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.places() != expected {
            assert!(
                Instant::now() < deadline,
                "{} instead of {expected} after {script}",
                self.places()
            );
            self.turn();
        }
        // It stays like that.
        for _ in 0..50 {
            self.turn();
        }
        assert_eq!(self.places(), expected, "{script}");
    }
}

#[test]
fn moving_elements_are_in_the_right_place() {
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

    browser.check("", "#.#.#.#.");
    // Again and again, as only the first move needs a display list.
    for _ in 0..3 {
        browser.check("element.style.transform = 'translateX(50px)'", ".##.#.#.");
        browser.check("element.style.transform = 'translateX(0px)'", "#.#.#.#.");
        browser.check("element.style.translate = '50px'", ".##.#.#.");
        // Two at once, one of them turned.
        browser.check(
            "element.style.translate = '0px'; last.style.transform = 'translateX(50px) rotate(90deg)'",
            "#.#.#..#",
        );
        browser.check("last.style.transform = 'translateX(0px)'", "#.#.#.#.");
        // Both ways of moving a box in a box, and what else a move comes with.
        browser.check("outer.style.transform = 'translateX(50px)'", "#..##.#.");
        browser.check("inner.style.transform = 'translateX(-50px)'", "#.#.#.#.");
        browser.check("outer.style.transform = 'translateX(0px)'", "##..#.#.");
        browser.check(
            "inner.style.transform = 'translateX(0px)'; inner.style.background = 'white'",
            "#...#.#.",
        );
        browser.check("inner.style.background = ''", "#.#.#.#.");
        browser.check("element.style.transform = 'scaleX(3)'", "###.#.#.");
        browser.check("element.style.transform = 'translateX(0px)'", "#.#.#.#.");
    }

    // Scripts learn the new place as well, and what is there to click on.
    let place = browser.evaluate(
        "element.style.transform = 'translateX(50px)';
        const place = element.getBoundingClientRect().left;
        place + ' ' + (document.elementFromPoint(75, 25) === element) + ' ' +
            (document.elementFromPoint(25, 25) === element)",
    );
    assert_eq!(place, JSValue::String("50 true false".to_owned()));
    browser.check("element.style.transform = 'translateX(0px)'", "#.#.#.#.");

    // A list has more to scroll when something in it moves out of sight.
    browser.check("entry.style.transform = 'translateX(1px)'", "#.#.#.#.");
    browser.check("entry.style.transform = 'translateX(200px)'", "#.#...#.");
    assert_eq!(browser.evaluate("list.scrollWidth"), JSValue::Number(250.0));
    browser.check("list.scrollLeft = 150", "#.#..##.");
    browser.check("entry.style.transform = 'translateX(0px)'", "#.#.#.#.");
    assert_eq!(browser.evaluate("list.scrollLeft"), JSValue::Number(0.0));

    browser.check("last.className = 'black start'", "#.#.#..#");
    // It also is where it was after a new display list for another reason.
    browser.check("element.style.background = 'white'", "..#.#..#");

    // Of two in the same place, one comes when the other one goes.
    browser.check(
        "for (const name of ['white', 'black']) {
            const box = document.body.appendChild(document.createElement('div'));
            box.id = 'box_' + name;
            box.style = 'left: 0; top: 0; transform: scale(0); background: ' + name;
        }",
        "..#.#..#",
    );
    for _ in 0..3 {
        browser.check(
            "box_white.style.transform = 'scale(0)'; box_black.style.transform = 'scale(1)'",
            "#.#.#..#",
        );
        browser.check(
            "box_white.style.transform = 'scale(1)'; box_black.style.transform = 'scale(0)'",
            "..#.#..#",
        );
    }
}
