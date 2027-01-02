//! Dragging a part of a page to another place on it. One test, because a process can have only one
//! engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Code, DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, Key, KeyState,
    KeyboardEvent, LoadStatus, Location, Modifiers, MouseButton, MouseButtonAction,
    MouseButtonEvent, MouseMoveEvent, NamedKey, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const PAGE: &str = r##"<!DOCTYPE html>
<style>
  body { margin: 0 }
  div, a { display: block; width: 100px; height: 50px }
  #end { background: #00f }
</style>
<div id="card" draggable="true">Card</div>
<div id="list"></div>
<div id="other"></div>
<a id="link" href="https://example.com/">Link</a>
<div id="field" draggable="true"><textarea style="height: 40px">Text</textarea></div>
<div id="end"></div>
<script>
  let heard = [];
  const names = [
    "pointerdown", "mousedown", "pointercancel", "pointerup", "mouseup", "click", "dragstart",
    "dragenter", "dragover", "dragleave", "drop", "dragend",
  ];
  for (const name of names) {
    addEventListener(name, (event) => {
      const last = heard.at(-1), now = `${name} ${event.target.id}`;
      if (last != now) heard.push(now);
    });
  }
  card.ondragstart = (event) => {
    event.dataTransfer.setData("text/plain", "card 1");
    event.dataTransfer.effectAllowed = "move";
  };
  list.ondragover = (event) => {
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    list.title = [event.dataTransfer.types, event.dataTransfer.getData("text")];
  };
  list.ondrop = (event) => {
    event.preventDefault();
    heard.push(`took ${event.dataTransfer.getData("text")}`);
  };
  addEventListener("dragend", (event) => heard.push(event.dataTransfer.dropEffect));
  link.ondragstart = (event) => {
    heard.push(event.dataTransfer.getData("url"));
    event.preventDefault();
  };
</script>"##;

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
        self.is_shown
            .set(picture.get_pixel(50, 275).0 == [0, 0, 255, 255]);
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

    /// Waits until this was heard last, and tells everything that was heard.
    fn heard(&self, last: &str) -> String {
        let deadline = Instant::now() + TIMEOUT;
        while self.text("heard.at(-1)") != last {
            assert!(Instant::now() < deadline, "heard {}", self.text("heard"));
        }
        self.text("heard.splice(0).join()")
    }

    fn button(&self, action: MouseButtonAction, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
        self.webview
            .notify_input_event(InputEvent::MouseButton(event));
    }

    fn move_to(&self, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point)));
        // Moves that come too fast are joined into one.
        let end = Instant::now() + Duration::from_millis(60);
        self.wait_until(|| Instant::now() >= end);
    }

    fn drag(&self, from: (f32, f32), stops: &[(f32, f32)]) {
        self.move_to(from.0, from.1);
        self.button(MouseButtonAction::Down, from.0, from.1);
        self.move_to(from.0 + 2., from.1);
        self.move_to(from.0 + 8., from.1);
        for (x, y) in stops {
            self.move_to(*x, *y);
        }
    }
}

#[test]
fn parts_of_a_page_can_be_dragged() {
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
    browser.wait_until(|| page.is_shown.get());
    let start = "pointerdown card,mousedown card,dragstart card,pointercancel card,\
                 dragenter card,dragover card";

    // To a place that takes it. While it is on its way, the place knows only its type.
    browser.drag((50., 25.), &[(50., 75.)]);
    browser.button(MouseButtonAction::Up, 50., 75.);
    let on_list = "dragenter list,dragleave card,dragover list";
    assert_eq!(
        browser.heard("move"),
        format!("{start},{on_list},took card 1,drop list,dragend card,move")
    );
    assert_eq!(browser.text("list.title"), "text/plain,");

    // To a place that doesn't want it.
    browser.drag((50., 25.), &[(50., 125.)]);
    browser.button(MouseButtonAction::Up, 50., 125.);
    let on_other = "dragenter other,dragleave card,dragover other,dragleave other";
    assert_eq!(
        browser.heard("none"),
        format!("{start},{on_other},dragend card,none")
    );

    // Given up over the right place.
    browser.drag((50., 25.), &[(50., 75.)]);
    for state in [KeyState::Down, KeyState::Up] {
        browser
            .webview
            .notify_input_event(InputEvent::Keyboard(KeyboardEvent::new_without_event(
                state,
                Key::Named(NamedKey::Escape),
                Code::Escape,
                Location::Standard,
                Modifiers::empty(),
                false,
                false,
            )));
    }
    assert_eq!(
        browser.heard("none"),
        format!("{start},{on_list},dragleave list,dragend card,none")
    );
    browser.button(MouseButtonAction::Up, 50., 75.);
    assert_eq!(browser.heard("pointerup list"), "pointerup list");

    // A link can be dragged too, but the page can refuse. Then what is around both places is
    // clicked.
    browser.drag((20., 175.), &[(20., 125.)]);
    browser.button(MouseButtonAction::Up, 20., 125.);
    assert_eq!(
        browser.heard("click "),
        "pointerdown link,mousedown link,https://example.com/,dragstart link,pointerup other,\
         mouseup other,click "
    );

    // In a text box, the mouse selects.
    browser.drag((20., 210.), &[(20., 125.)]);
    browser.button(MouseButtonAction::Up, 20., 125.);
    assert!(!browser.heard("click ").contains("drag"));

    // A press alone is still a click.
    browser.move_to(50., 25.);
    browser.button(MouseButtonAction::Down, 50., 25.);
    browser.button(MouseButtonAction::Up, 50., 25.);
    assert_eq!(
        browser.heard("click card"),
        "pointerdown card,mousedown card,pointerup card,mouseup card,click card"
    );

    // A page that cancels `pointerdown` hears of no mouse, but of the click.
    browser.text("card.onpointerdown = (event) => event.preventDefault()");
    browser.button(MouseButtonAction::Down, 50., 25.);
    browser.button(MouseButtonAction::Up, 50., 25.);
    assert_eq!(
        browser.heard("click card"),
        "pointerdown card,pointerup card,click card"
    );
}
