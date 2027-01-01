//! Checks that pages hear when their tab goes to the back and when it returns, and only then. All in
//! one test, because a process can have only one Servo.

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

const TIMEOUT: Duration = Duration::from_secs(30);

/// Writes down the state at the start and with each event, also those of a frame.
const PAGE: &str = r#"<!DOCTYPE html><meta charset=utf-8><script>
var log = [document.visibilityState];
var note = (name, page) => log.push(name + page.visibilityState + (page.hidden ? "!" : ""));
document.addEventListener("visibilitychange", () => note("", document));
addEventListener("pageshow", (event) => event.persisted && log.push("back"));
let ticks = 0;
setInterval(() => ticks++, 100);
</script>
<iframe srcdoc="<script>parent.log.push('frame:' + document.visibilityState);
document.onvisibilitychange = () => parent.note('frame:', document)</script>"></iframe>"#;

/// Plays ten seconds of silence. Without a click, only muted sound may start.
const SOUND: &str = r#"
var bytes = new Uint8Array(44 + 80000).fill(128);
var view = new DataView(bytes.buffer);
[...'RIFF'].forEach((letter, i) => bytes[i] = letter.charCodeAt());
[...'WAVEfmt '].forEach((letter, i) => bytes[8 + i] = letter.charCodeAt());
[...'data'].forEach((letter, i) => bytes[36 + i] = letter.charCodeAt());
view.setUint32(4, 36 + 80000, true);
view.setUint32(16, 16, true);
view.setUint16(20, 1, true);
view.setUint16(22, 1, true);
view.setUint32(24, 8000, true);
view.setUint32(28, 8000, true);
view.setUint16(32, 1, true);
view.setUint16(34, 8, true);
view.setUint32(40, 80000, true);
var sound = new Audio(URL.createObjectURL(new Blob([bytes], { type: 'audio/wav' })));
sound.muted = true;
sound.loop = true;
sound.play();
1"#;

#[derive(Default)]
struct Page {
    has_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.has_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, view: WebView) {
        view.paint();
    }
}

fn wait_until(servo: &Servo, what: &str, mut is_done: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !is_done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

fn ask(servo: &Servo, view: &WebView, script: &str) -> JSValue {
    let answer = Rc::new(RefCell::new(None));
    let place = answer.clone();
    view.evaluate_javascript(script, move |value| *place.borrow_mut() = Some(value));
    wait_until(servo, script, || answer.borrow().is_some());
    answer.take().unwrap().unwrap()
}

/// Waits a little longer than until the page has as many notes, as there may be too many.
fn check(servo: &Servo, view: &WebView, what: &str, expected: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut settled = None;
    loop {
        let JSValue::String(log) = ask(servo, view, "log.join()") else {
            panic!("{what}: no notes");
        };
        let is_long_enough = log.split(',').count() >= expected.len();
        let now = Instant::now();
        let is_settled =
            is_long_enough && now - *settled.get_or_insert(now) > Duration::from_millis(300);
        if is_settled || now > deadline {
            let (mut found, mut expected) = (log.split(',').collect::<Vec<_>>(), expected.to_vec());
            // Whether the page or its frame is first does not matter.
            found.sort_unstable();
            expected.sort_unstable();
            assert_eq!(found, expected, "{what}: {log}");
            ask(servo, view, "log.length = 0; 1");
            return;
        }
    }
}

#[test]
fn pages_hear_when_their_tab_is_hidden() {
    let servo = ServoBuilder::default().build();
    let context = || {
        let context = SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap();
        context.make_current().unwrap();
        Rc::new(context)
    };
    let (first, second) = (context(), context());
    let encoded: String = url::form_urlencoded::byte_serialize(PAGE.as_bytes()).collect();
    let url = Url::parse(&format!("data:text/html,{}", encoded.replace('+', "%20"))).unwrap();
    let open = || {
        let page = Rc::new(Page::default());
        let view = WebViewBuilder::new(&servo, first.clone())
            .delegate(page.clone())
            .url(url.clone())
            .build();
        (page, view)
    };

    let (page, view) = open();
    wait_until(&servo, "loading", || page.has_loaded.get());
    check(&servo, &view, "at first", &["visible", "frame:visible"]);
    ask(&servo, &view, SOUND);
    wait_until(&servo, "sound", || {
        ask(&servo, &view, "sound.currentTime > 0") == JSValue::Boolean(true)
    });
    view.hide();
    check(&servo, &view, "hidden", &["hidden!", "frame:hidden!"]);
    // Sound goes on, also what was started before.
    let time = ask(&servo, &view, "sound.currentTime");
    wait_until(&servo, "sound in the back", || {
        matches!((ask(&servo, &view, "sound.currentTime"), &time),
            (JSValue::Number(now), JSValue::Number(before)) if now > before + 0.5)
    });
    // The page goes on, only more slowly.
    let ticks = ask(&servo, &view, "ticks");
    wait_until(&servo, "a tick", || ask(&servo, &view, "ticks") != ticks);
    // A frame that is new in a hidden page never was visible.
    let frame = "const frame = document.createElement('iframe');
        document.body.append(frame);
        frame.contentDocument.onvisibilitychange = () => log.push('late');
        log.push('new:' + frame.contentDocument.visibilityState); 1";
    ask(&servo, &view, frame);
    check(&servo, &view, "a new frame", &["new:hidden"]);
    view.show();
    check(
        &servo,
        &view,
        "shown",
        &["visible", "frame:visible", "late"],
    );
    view.show();
    check(&servo, &view, "shown twice", &[""]);

    // A tab that goes to another window stays visible.
    view.move_to(second.clone(), page.clone());
    view.show();
    check(&servo, &view, "moved", &[""]);

    // One that is opened in the back.
    let (page, back) = open();
    back.hide();
    wait_until(&servo, "loading in the back", || page.has_loaded.get());
    check(&servo, &back, "in the back", &["hidden", "frame:hidden"]);
    back.show();
    check(&servo, &back, "chosen", &["visible", "frame:visible"]);
}
