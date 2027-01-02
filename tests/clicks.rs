//! What a page hears of the mouse. One test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, LoadStatus, Modifiers,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseLeftViewportEvent, MouseMoveEvent,
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    TouchEvent, TouchEventType, TouchId, TouchPointerType, WebViewDelegate,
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

    fn finger(&self, kind: TouchEventType, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        let touch = TouchEvent::new(kind, TouchId(1), point, TouchPointerType::Touch);
        self.webview.notify_input_event(InputEvent::Touch(touch));
    }

    /// Moves a finger up by 90 pixels.
    fn swipe(&self, x: f32, y: f32) {
        self.finger(TouchEventType::Down, x, y);
        for step in 1..=6 {
            self.finger(TouchEventType::Move, x, y - 15.0 * step as f32);
            self.spin_for(Duration::from_millis(40));
        }
        self.finger(TouchEventType::Up, x, y - 90.0);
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
    servo::TOUCH_POINTS.store(5, std::sync::atomic::Ordering::Relaxed);
    let servo = ServoBuilder::default()
        .preferences(sanderling::engine::preferences(false))
        .build();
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
        // The mouse was last seen on the menu. The box itself has a name, its inside does not.
        "out,pointerdown  0,mousedown  1,click item 1"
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

    // The page moves below the mouse, which rests. Lists mark the row that is there now.
    browser.move_to(15.0, 10.0);
    browser.text(
        "document.body.innerHTML = '<style>p { margin: 0; height: 50px } p:hover { color: red }</style>' + \
         '<p id=one></p><p id=two></p>' + '<p></p>'.repeat(40), \
         document.onmousemove = () => { moves++ }",
    );
    let hovered = "Array.from(document.querySelectorAll('p:hover'), (row) => row.id)";
    browser.wait_until(|| browser.text(hovered) == "one");
    browser.text("scrollTo(0, 50), moves = 0, heard = [], two.onmouseout = () => heard.push('left two')");
    browser.wait_until(|| browser.text(hovered) == "two");
    browser.text("scrollTo(0, 0)");
    browser.wait_until(|| browser.text(hovered) == "one");
    assert_eq!(browser.text("heard + moves"), "left two0");

    // A handle that is dragged stays marked while the mouse is somewhere else, until it is let go
    // or taken out of the page.
    browser.text("one.onpointerdown = (event) => one.setPointerCapture(event.pointerId)");
    browser.text("one.onlostpointercapture = (event) => heard.push(one.hasPointerCapture(0)), heard = []");
    browser.button(MouseButtonAction::Down, 15.0, 10.0);
    browser.move_to(15.0, 60.0);
    browser.move_to(15.0, 70.0);
    browser.text("document.body.offsetWidth");
    assert_eq!(browser.text(hovered), "one");
    browser.button(MouseButtonAction::Up, 15.0, 70.0);
    browser.wait_until(|| browser.text(hovered) == "two");
    assert_eq!(browser.text("heard.splice(0)"), "pointerdown one 0,mousedown one 1,false,click one 1");
    browser.button(MouseButtonAction::Down, 15.0, 10.0);
    browser.wait_until(|| browser.text("one.hasPointerCapture(0)") == "true");
    browser.text("one.after(one)");
    assert_eq!(browser.text("one.hasPointerCapture(0)"), "false");
    browser.move_to(15.0, 60.0);
    browser.wait_until(|| browser.text(hovered) == "two");
    browser.button(MouseButtonAction::Up, 15.0, 60.0);

    // A finger scrolls the page and then is no pointer any more, except where the page wants to have
    // it for itself. A tap is a click.
    browser.leave();
    browser.text(
        "document.body.innerHTML = '<div id=plain style=\"height: 200px; width: auto\"></div>' + \
         '<div style=\"touch-action: none; height: 200px; width: auto\"><b id=map style=\"display: block; height: 200px\"></b></div>' + \
         '<div style=\"height: 3000px\"></div>', scrollTo(0, 0), heard = []",
    );
    browser.text(
        "['pointerup', 'pointercancel', 'touchend'].forEach((name) => addEventListener(name, \
         (event) => heard.push(name + ' ' + event.target.id)))",
    );
    browser.spin_for(Duration::from_millis(200));
    browser.swipe(100.0, 380.0);
    browser.wait_until(|| browser.text("heard").contains("touchend"));
    assert_eq!(
        browser.text("heard.splice(0) + ' ' + scrollY"),
        "pointerdown map 0,pointerup map,touchend map 0"
    );
    // What pages ask to find out about touch screens. The mouse is still the first choice.
    assert_eq!(
        browser.text(
            "[navigator.maxTouchPoints, 'ontouchstart' in window, \
             ...['any-pointer: coarse', 'any-pointer: fine', 'pointer: coarse', 'hover'] \
             .map((what) => matchMedia(`(${what})`).matches)].join()"
        ),
        "5,true,true,true,false,true"
    );
    browser.swipe(100.0, 180.0);
    browser.wait_until(|| browser.text("heard").contains("touchend"));
    assert_eq!(
        browser.text("heard.splice(0)"),
        "pointerdown plain 0,pointercancel plain,touchend plain"
    );
    browser.wait_until(|| browser.text("scrollY >= 50") == "true");
    // Until it rests.
    browser.spin_for(Duration::from_millis(1500));
    browser.text("scrollTo(0, 0)");
    browser.spin_for(Duration::from_millis(200));
    browser.finger(TouchEventType::Down, 100.0, 100.0);
    browser.finger(TouchEventType::Up, 100.0, 100.0);
    browser.wait_until(|| browser.text("heard").contains("click plain 1"));

    // Whoever lets go outside of the page or the frame has still let go, and that is no click.
    browser.text(
        "document.body.innerHTML = '<div id=plain style=\"height: 200px\"></div>\
         <iframe style=\"border: 0; width: 200px; height: 100px\" srcdoc=\"<body style=height:90px>\"></iframe>', \
         dragged = []",
    );
    browser.wait_until(|| browser.text("frames[0]?.document.body?.style.height") == "90px");
    browser.text(
        "dragged = [], ['mousemove', 'mouseup', 'click'].forEach((name) => [window, frames[0]].forEach((where, index) => \
         where.addEventListener(name, (event) => dragged.push([name, index, event.clientX, event.clientY, event.buttons].join(' ')))))",
    );
    browser.spin_for(Duration::from_millis(200));
    browser.button(MouseButtonAction::Down, 100.0, 100.0);
    browser.move_to(100.0, -30.0);
    browser.wait_until(|| browser.text("dragged.length") == "1");
    browser.button(MouseButtonAction::Up, 500.0, 100.0);
    browser.wait_until(|| browser.text("dragged.length") == "2");
    assert_eq!(
        browser.text("dragged.splice(0)"),
        "mousemove 0 100 -30 1,mouseup 0 500 100 0"
    );
    let top: f32 = browser
        .text("document.querySelector('iframe').getBoundingClientRect().top")
        .parse()
        .unwrap();
    browser.button(MouseButtonAction::Down, 58.0, top + 50.0);
    browser.move_to(58.0, top - 50.0);
    browser.wait_until(|| browser.text("dragged.length") == "1");
    browser.button(MouseButtonAction::Up, 58.0, top - 50.0);
    browser.wait_until(|| browser.text("dragged.length") == "2");
    browser.move_to(60.0, 20.0);
    browser.wait_until(|| browser.text("dragged.length") == "3");
    assert_eq!(
        browser.text("dragged.splice(0)"),
        "mousemove 1 58 -50 1,mouseup 1 58 -50 0,mousemove 0 60 20 0"
    );

    // A page that the frame has left hears nothing more, also while the button is still held.
    browser.text(
        "gone = [], frames[0].onmousedown = () => document.querySelector('iframe').srcdoc = '<body id=next>', \
         ['mousemove', 'mouseup'].forEach((name) => frames[0].addEventListener(name, () => gone.push(name)))",
    );
    browser.button(MouseButtonAction::Down, 60.0, top + 50.0);
    browser.wait_until(|| browser.text("frames[0]?.document.body?.id") == "next");
    browser.spin_for(Duration::from_millis(300));
    browser.text("gone = [], dragged = []");
    browser.move_to(58.0, top - 50.0);
    browser.wait_until(|| browser.text("dragged.length") == "1");
    browser.button(MouseButtonAction::Up, 58.0, top - 50.0);
    browser.wait_until(|| browser.text("dragged.length") == "2");
    assert!(browser.text("dragged + ''").starts_with("mousemove 0 58 "));
    assert_eq!(browser.text("gone.length"), "0");
}
