//! What a page hears of the mouse. One test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, LoadStatus, Modifiers,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseLeftViewportEvent, MouseMoveEvent,
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// A menu that closes when the mouse leaves it, and a box whose inside is made anew when pressed.
const PAGE: &str = r##"<!DOCTYPE html>
<style>
  body { margin: 0 }
  div { width: 200px; height: 50px }
  #film { background: #0f0 }
  #item b { display: block; height: 50px }
</style>
<div id="menu"><a id="link" href="#home">Home</a></div>
<div id="item"><b>Play</b></div>
<div id="film"></div>
<script>
  let heard = [];
  menu.onmouseenter = () => { heard.push("in"); link.hidden = false; };
  menu.onmouseleave = () => { heard.push("out"); link.hidden = true; };
  item.onmousedown = () => { item.innerHTML = "<b>Pause</b>"; };
  // As a player that takes a long press for something else than a click.
  let pressed, held;
  film.onmousedown = (event) => {
    pressed = event.timeStamp;
    setTimeout(() => heard.push("long press"), 200);
    for (const end = performance.now() + 600; performance.now() < end;);
  };
  film.onmouseup = (event) => { heard.push("up"); held = event.timeStamp - pressed; };
  for (const name of ["pointerdown", "mousedown", "click"]) {
    addEventListener(name, (event) => {
      const keys = (event.altKey ? " alt" : "") + (event.metaKey ? " meta" : "");
      heard.push(`${name} ${event.target.id} ${event.detail}${keys}`);
    });
  }
</script>"##;

/// Places in the window and their colours, once everything is painted.
const SHOWN: [(u32, u32, [u8; 4]); 1] = [(15, 120, [0, 255, 0, 255])];

struct Page {
    context: Rc<SoftwareRenderingContext>,
    is_loaded: Cell<bool>,
    is_shown: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        let window = DeviceIntRect::from_size(DeviceIntSize::new(400, 400));
        let picture = self.context.read_to_image(window).unwrap();
        let is_shown = SHOWN
            .iter()
            .all(|(x, y, color)| picture.get_pixel(*x, *y).0 == *color);
        self.is_shown.set(is_shown);
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
}

impl Browser {
    fn wait_until(&self, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn spin_for(&self, time: Duration) {
        let end = Instant::now() + time;
        self.wait_until(|| Instant::now() >= end);
    }

    fn text(&self, script: &str) -> String {
        let answer = Rc::new(RefCell::new(None));
        let slot = answer.clone();
        let script = format!("String({script})");
        self.webview.evaluate_javascript(script, move |result| {
            *slot.borrow_mut() = Some(result);
        });
        self.wait_until(|| answer.borrow().is_some());
        match answer.take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{other:?}"),
        }
    }

    /// What the page heard, once a click has come.
    fn heard(&self) -> String {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let text = self.text("heard.join()");
            if text.contains("click") {
                self.text("heard = []");
                return text;
            }
            assert!(Instant::now() < deadline, "no click: {text}");
        }
    }

    fn move_to(&self, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point)));
    }

    fn leave(&self) {
        self.webview
            .notify_input_event(InputEvent::MouseLeftViewport(
                MouseLeftViewportEvent::default(),
            ));
    }

    fn button(&self, action: MouseButtonAction, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
        self.webview
            .notify_input_event(InputEvent::MouseButton(event));
    }
}

#[test]
fn clicks() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page {
        context: context.clone(),
        is_loaded: Cell::new(false),
        is_shown: Cell::new(false),
    });
    let mut url = Url::parse("data:text/html,").unwrap();
    let text: String = url::form_urlencoded::byte_serialize(PAGE.as_bytes()).collect();
    url.set_path(&format!("text/html,{}", text.replace('+', "%20")));
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(url)
        .build();
    webview.show();
    let browser = Browser { servo, webview };
    browser.wait_until(|| page.is_loaded.get());
    // A click finds only what has been painted, and the first pictures can be empty ones.
    browser.wait_until(|| page.is_shown.get());

    // The mouse leaves for less than a frame and is back with a press.
    let (x, y) = (15.0, 10.0);
    browser.move_to(x, y);
    browser.leave();
    browser.move_to(x, y);
    browser.button(MouseButtonAction::Down, x, y);
    browser.button(MouseButtonAction::Up, x, y);
    assert_eq!(
        browser.heard(),
        "in,out,in,pointerdown link 0,mousedown link 1,click link 1"
    );
    assert_eq!(browser.text("link.hidden"), "false");

    // What was pressed is gone when the button comes up.
    let (x, y) = (15.0, 70.0);
    browser.button(MouseButtonAction::Down, x, y);
    assert_eq!(
        {
            browser.wait_until(|| browser.text("item.textContent") == "Pause");
            browser.button(MouseButtonAction::Up, x, y);
            browser.heard()
        },
        // The box itself has a name, its inside does not.
        "pointerdown  0,mousedown  1,click item 1"
    );

    // The box around it is no longer pressed, and once the mouse has gone, it is not below it either.
    assert_eq!(browser.text("item.matches(':active')"), "false");
    browser.move_to(300.0, 300.0);
    browser.wait_until(|| browser.text("item.matches(':hover')") == "false");
    browser.move_to(x, y);
    browser.wait_until(|| browser.text("item.matches(':hover')") == "true");

    // Alt goes down here and comes up in another window.
    browser.servo.set_held_modifiers(Modifiers::ALT);
    browser.button(MouseButtonAction::Down, x, y);
    browser.button(MouseButtonAction::Up, x, y);
    assert!(browser.heard().contains(" alt"));
    browser.servo.set_held_modifiers(Modifiers::empty());
    browser.button(MouseButtonAction::Down, x, y);
    browser.button(MouseButtonAction::Up, x, y);
    assert!(!browser.heard().contains("alt"));

    // The page is busy when the button comes up, and a timer is due before the page is done.
    let (x, y) = (15.0, 120.0);
    browser.button(MouseButtonAction::Down, x, y);
    browser.spin_for(Duration::from_millis(100));
    browser.button(MouseButtonAction::Up, x, y);
    assert_eq!(
        browser.heard(),
        "pointerdown film 0,mousedown film 1,up,click film 1"
    );
    let held: f64 = browser.text("held").parse().unwrap();
    assert!((90.0..400.0).contains(&held), "held for {held} ms");
}
