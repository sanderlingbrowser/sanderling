//! Checks that the mouse wheel scrolls all the way, each time, that a page can prevent it, that a
//! page coasts after a swipe on a touchpad until the user does something else, and that new frames
//! in a page do not make it flicker. A page that scrolls faster than it can be drawn must not lag
//! behind. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, Key, KeyState,
    KeyboardEvent, LoadStatus, MouseButton, MouseButtonAction, MouseButtonEvent, NamedKey,
    Preferences, REDUCES_MOTION, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate, WheelDelta, WheelEvent, WheelMode,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const NOTCH: f64 = 100.0;

/// Blank, so that scrolling changes nothing that can be seen.
const BLANK: &str = "<body style='height: 5000px'>";
const STRIPES: &str = "<body style='height: 5000px;
    background: repeating-linear-gradient(red, blue 90px)'>";
/// A box at the left, which comes under the mouse once the page has scrolled.
const WITH_BOX: &str = "<body style='height: 20000px; margin: 0'>
    <div id=box style='position: absolute; top: 450px; height: 300px; width: 100%; overflow: auto'>
    <p style='height: 5000px'>";

const PREVENTING: &str = "<body style='height: 5000px'><script>
    addEventListener('wheel', (event) => event.preventDefault(), { passive: false });
</script>";

/// Gets something new at its top on each of the first scroll events.
const GROWING_ABOVE: &str = "<body style='height: 5000px; margin: 0'><script>
    let left = 5;
    addEventListener('scroll', () => {
        if (scrollY < 500 || !left) return;
        left--;
        document.body.insertAdjacentHTML('afterbegin', '<p style=\"height: 300px; margin: 0\">new');
    });
</script><div>What is read</div>";

/// The bar at its top gets lower once one scrolls. Counts how often what is read moves back.
const SHRINKING_BAR: &str = "<body style='margin: 0'>
    <header style='position: sticky; top: 0; height: 200px'>Bar</header><script>
    document.body.insertAdjacentHTML('beforeend', '<p style=\"height: 60px; margin: 0\">x</p>'.repeat(300));
    const bar = document.querySelector('header');
    const line = document.querySelectorAll('p')[20];
    addEventListener('scroll', () => bar.style.height = scrollY > 50 ? '60px' : '200px');
    let last = Infinity, back = 0;
    function look() {
        const now = line.getBoundingClientRect().top;
        if (now > last + 3) back++;
        last = now;
        requestAnimationFrame(look);
    }
    look();
</script>";

/// Takes a few milliseconds to draw, and ends in blue.
const MUCH_TEXT: &str = "<body style='margin: 0'><script>
    for (let i = 0; i < 2000; i++) {
        const text = document.createElement('p');
        text.textContent = `${i} `.repeat(60);
        document.body.append(text);
    }
    const end = document.createElement('div');
    end.style = 'height: 1000px; background: blue';
    document.body.append(end);
    function scrollInSteps() {
        for (let i = 0; i < 2000; i++) scrollBy(0, 10);
        scrollTo(0, document.documentElement.scrollHeight);
    }
</script>";

/// Red at the top, which must not show once it is scrolled down.
const ADDING_FRAMES: &str = "<body style='margin: 0; height: 5000px;
    background: linear-gradient(red 1000px, blue 1000px)'><script>
    function addFrames() {
        let left = 20;
        const timer = setInterval(() => {
            const frame = document.createElement('iframe');
            frame.srcdoc = 'An ad';
            document.body.append(frame);
            if (--left == 0) { clearInterval(timer); document.title = 'done'; }
        }, 30);
    }
</script>";

/// A blue frame that goes to another blue page again and again.
const REFRESHING_FRAME: &str = "<body style='margin: 0; background: red'>
    <iframe style='border: 0; display: block; width: 400px; height: 400px'></iframe><script>
    const frame = document.querySelector('iframe');
    let left = 20;
    function refresh() {
        frame.src = `data:text/html,<body style='background: blue'>${left}`;
    }
    frame.onload = () => {
        if (!frame.src) return;
        if (--left == 0) document.title = 'done'; else setTimeout(refresh, 30);
    };
    refresh();
</script>";

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

struct Page {
    context: Rc<SoftwareRenderingContext>,
    is_loaded: Cell<bool>,
    /// The colour near the middle of each picture, where it is not the same as before.
    colors: RefCell<Vec<[u8; 4]>>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        let place = DeviceIntPoint::new(200, 300);
        let area = DeviceIntRect::from_origin_and_size(place, DeviceIntSize::new(1, 1));
        let image = self.context.read_to_image(area).unwrap();
        let color = image.get_pixel(0, 0).0;
        let mut colors = self.colors.borrow_mut();
        if colors.last() != Some(&color) {
            colors.push(color);
        }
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

    fn open(&self, page: &str) {
        self.page.is_loaded.set(false);
        let url = format!("data:text/html,<!DOCTYPE html>{page}");
        self.webview.load(Url::parse(&url).unwrap());
        self.wait_until("page load", || self.page.is_loaded.get());
        self.wait(Duration::from_millis(300));
    }

    fn turn_wheel(&self) {
        let delta = WheelDelta {
            x: 0.0,
            y: -NOTCH,
            z: 0.0,
            mode: WheelMode::DeltaLine,
        };
        let point = DevicePoint::new(200.0, 200.0);
        self.webview
            .notify_input_event(InputEvent::Wheel(WheelEvent::new(
                delta,
                point.into(),
                Default::default(),
            )));
    }

    /// Swipes up over 200 pixels, at 1250 pixels per second. The fingers are lifted after a `pause`.
    fn swipe(&self, pause: u64) {
        for _ in 0..20 {
            self.move_fingers(-10.0, false);
            self.wait(Duration::from_millis(8));
        }
        self.wait(Duration::from_millis(pause));
        self.move_fingers(0.0, true);
    }

    fn move_fingers(&self, y: f64, are_lifted: bool) {
        let delta = WheelDelta {
            x: 0.0,
            y,
            z: 0.0,
            mode: WheelMode::DeltaPixel,
        };
        let point = DevicePoint::new(200.0, 200.0);
        let mut event = WheelEvent::new(delta, point.into(), Default::default());
        event.fingers_lifted = are_lifted;
        self.webview.notify_input_event(InputEvent::Wheel(event));
    }

    /// How far the page coasts after this. Waits until it stays where it is.
    fn distance_to_rest(&self) -> f64 {
        let start = self.scroll_position();
        let mut last = f64::NAN;
        let mut position = start;
        let deadline = Instant::now() + TIMEOUT;
        while position != last {
            assert!(Instant::now() < deadline, "the page does not come to rest");
            last = position;
            self.wait(Duration::from_millis(400));
            position = self.scroll_position();
        }
        last - start
    }

    fn scroll_position(&self) -> f64 {
        match self.run("scrollY") {
            JSValue::Number(position) => position,
            other => panic!("{other:?}"),
        }
    }

    fn is_done(&self) -> bool {
        self.webview.page_title().as_deref() == Some("done")
    }

    fn run(&self, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let result_in_callback = result.clone();
        self.webview.evaluate_javascript(script, move |value| {
            *result_in_callback.borrow_mut() = Some(value);
        });
        self.wait_until("script", || result.borrow().is_some());
        match result.borrow_mut().take() {
            Some(Ok(value)) => value,
            other => panic!("{other:?}"),
        }
    }
}

fn check_coasting(browser: &Browser) {
    for page in [STRIPES, BLANK, WITH_BOX] {
        browser.open(page);
        browser.swipe(0);
        let distance = browser.distance_to_rest();
        // Less than the 400 that it is without delay, as the script that asks for it takes time.
        assert!(distance > 100.0, "{distance}: {page}");
        let position = browser.scroll_position();
        assert!((350.0..1000.0).contains(&position), "{position}: {page}");
    }
    // The box came under the mouse on the way.
    assert_eq!(browser.run("box.scrollTop"), JSValue::Number(0.0));

    browser.open(BLANK);
    browser.swipe(200);
    browser.distance_to_rest();
    assert!(
        (browser.scroll_position() - 200.0).abs() < 1.0,
        "the fingers had stopped"
    );

    let click = || {
        let point = DevicePoint::new(200.0, 200.0).into();
        let event = MouseButtonEvent::new(MouseButtonAction::Down, MouseButton::Secondary, point);
        InputEvent::MouseButton(event)
    };
    let key = || {
        let key = Key::Named(NamedKey::Shift);
        InputEvent::Keyboard(KeyboardEvent::from_state_and_key(KeyState::Down, key))
    };
    for (what, event) in [("click", click()), ("key", key())] {
        browser.open(BLANK);
        browser.swipe(0);
        browser.wait(Duration::from_millis(50));
        browser.webview.notify_input_event(event);
        browser.wait(Duration::from_millis(50));
        assert_eq!(browser.distance_to_rest(), 0.0, "goes on after a {what}");
    }

    browser.open(BLANK);
    browser.swipe(0);
    browser.move_fingers(10.0, false);
    browser.wait(Duration::from_millis(50));
    assert_eq!(
        browser.distance_to_rest(),
        0.0,
        "goes on after the fingers are back"
    );

    browser.open(BLANK);
    browser.swipe(0);
    browser.webview.hide();
    browser.wait(Duration::from_millis(50));
    browser.webview.show();
    browser.wait(Duration::from_millis(50));
    assert_eq!(
        browser.distance_to_rest(),
        0.0,
        "goes on after it was hidden"
    );

    // Another page must not get what is left.
    browser.open(BLANK);
    browser.swipe(0);
    browser.open(STRIPES);
    assert_eq!(browser.scroll_position(), 0.0);

    REDUCES_MOTION.store(true, Ordering::Relaxed);
    browser.open(BLANK);
    browser.swipe(0);
    browser.distance_to_rest();
    assert!(
        (browser.scroll_position() - 200.0).abs() < 1.0,
        "motion is to be reduced"
    );
    REDUCES_MOTION.store(false, Ordering::Relaxed);
}

#[test]
fn wheel_scrolls_each_time() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences::default())
        .build();
    let page = Rc::new(Page {
        context: context.clone(),
        is_loaded: Cell::new(false),
        colors: RefCell::default(),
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

    for page in [STRIPES, BLANK] {
        browser.open(page);
        for notch in 1..=4 {
            browser.turn_wheel();
            let expected = f64::from(notch) * NOTCH;
            // Not after a fixed time: on a busy machine one picture can take half a second.
            browser.wait_until("a notch to scroll all the way", || {
                browser.scroll_position() > expected - 1.0
            });
            // Longer than what counts as one turn of the wheel.
            browser.wait(Duration::from_millis(600));
            let position = browser.scroll_position();
            assert!(
                (position - expected).abs() < 1.0,
                "{position} instead of {expected}: {page}"
            );
        }
        for _ in 0..3 {
            browser.turn_wheel();
        }
        browser.wait_until("three notches at once", || {
            (browser.scroll_position() - 7.0 * NOTCH).abs() < 1.0
        });
    }

    browser.open(PREVENTING);
    browser.turn_wheel();
    browser.wait(Duration::from_millis(600));
    assert_eq!(browser.scroll_position(), 0.0);

    browser.swipe(0);
    assert_eq!(browser.distance_to_rest(), 0.0);
    assert_eq!(browser.scroll_position(), 0.0);

    check_coasting(&browser);

    // The wheel turns on while the page grows above what is shown, which must not move for it.
    browser.open(GROWING_ABOVE);
    browser.run(
        "document.body.insertAdjacentHTML('beforeend', '<p>x</p>'.repeat(200)); scrollTo(0, 600)",
    );
    browser.wait(Duration::from_millis(300));
    browser.turn_wheel();
    browser.turn_wheel();
    browser.wait(Duration::from_millis(1000));
    let position = browser.scroll_position();
    let expected = 600.0 + 2.0 * NOTCH + 5.0 * 300.0;
    assert!(
        (position - expected).abs() < 1.0,
        "{position} instead of {expected}"
    );

    for gap in [20, 60, 150, 600] {
        browser.open(SHRINKING_BAR);
        for _ in 0..8 {
            browser.turn_wheel();
            browser.wait(Duration::from_millis(gap));
        }
        browser.wait(Duration::from_millis(600));
        let JSValue::Number(back) = browser.run("back") else {
            panic!("no count");
        };
        let position = browser.scroll_position();
        assert_eq!(back, 0.0, "moved back with {gap} ms between notches");
        assert!(
            (position - 8.0 * NOTCH).abs() < 1.0,
            "{position} with {gap} ms between notches"
        );
    }

    browser.open(ADDING_FRAMES);
    browser.run("scrollTo(0, 2000)");
    browser.wait_until("the lower part of the page", || {
        browser.page.colors.borrow().last() == Some(&BLUE)
    });
    browser.page.colors.borrow_mut().clear();
    browser.run("addFrames()");
    browser.wait_until("the frames", || browser.is_done());
    browser.wait(Duration::from_millis(300));
    let colors = browser.page.colors.take();
    assert!(!colors.contains(&RED), "the page jumped to its top");

    browser.open(REFRESHING_FRAME);
    browser.wait_until("the refreshed frame", || browser.is_done());
    browser.wait(Duration::from_millis(300));
    let colors = browser.page.colors.take();
    // The page before is blue too. This one is red until its frame shows, unless both show at once.
    if let Some(start) = colors.iter().position(|color| *color == RED) {
        assert_eq!(colors[start..], [RED, BLUE], "the frame went blank");
    }

    browser.open(MUCH_TEXT);
    browser.run("scrollInSteps()");
    let scrolled = Instant::now();
    browser.wait_until("the end of the page", || {
        browser.page.colors.borrow().last() == Some(&BLUE)
    });
    let delay = scrolled.elapsed();
    println!("the end of the page shows after {delay:?}");
    assert!(delay < Duration::from_secs(1), "{delay:?}");
}
