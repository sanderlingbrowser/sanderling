//! A page that puts new contents in place of what was clicked, as many do, shows none of it
//! as selected. One test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DevicePoint, InputEvent, InputEventId, InputEventResult, JSValue, LoadStatus, MouseButton,
    MouseButtonAction, MouseButtonEvent, MouseMoveEvent, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 400;

/// `app` shows only those of its children that have a slot, `list` shows all of them.
const PAGE: &str = r##"<!DOCTYPE html>
<style>
  body { margin: 0; font: 20px sans-serif }
  ::selection { background: rgb(255, 0, 0) }
  p, a { display: block; margin: 0; height: 40px }
</style>
<div id="app"></div>
<div id="list"></div>
<p id="last">Below all of it</p>
<script>
  app.attachShadow({ mode: "open" }).innerHTML =
    "<p style='margin: 0; height: 40px'>Bar</p><slot name=old></slot><slot name=new></slot>";
  function reset() {
    getSelection().removeAllRanges();
    app.innerHTML = "<a slot=old href='#a'>First post</a><i>not shown</i>";
    list.innerHTML = "<p>Kept</p><a href='#b'>Second post</a>";
  }
  reset();
  addEventListener("click", (event) => {
    event.preventDefault();
    const old = event.target.closest("a");
    if (!old) return;
    const parent = old.parentNode;
    old.remove();
    if (parent === app) app.insertAdjacentHTML("beforeend", "<p slot=new>New page</p>");
  });
</script>"##;

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
    handled_inputs: Cell<usize>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_input_event_handled(&self, _: WebView, _: InputEventId, _: InputEventResult) {
        self.handled_inputs.set(self.handled_inputs.get() + 1);
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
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
        self.webview
            .evaluate_javascript(format!("String({script})"), move |result| {
                *slot.borrow_mut() = Some(result);
            });
        self.wait_until(|| answer.borrow().is_some());
        match answer.take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn send(&self, event: InputEvent) {
        let handled_inputs = self.page.handled_inputs.get();
        self.webview.notify_input_event(event);
        self.wait_until(|| self.page.handled_inputs.get() > handled_inputs);
    }

    fn move_to(&self, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        self.send(InputEvent::MouseMove(MouseMoveEvent::new(point)));
    }

    fn button(&self, action: MouseButtonAction, x: f32, y: f32) {
        self.move_to(x, y);
        self.send(InputEvent::MouseButton(MouseButtonEvent::new(
            action,
            MouseButton::Primary,
            DevicePoint::new(x, y).into(),
        )));
    }

    /// The rows of the picture with the colour of selected text.
    fn selected_rows(&self) -> Vec<u32> {
        let end = Instant::now() + Duration::from_millis(400);
        self.wait_until(|| Instant::now() >= end);
        // Waits until all of it is drawn, which can take longer on a slow machine.
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        self.webview.take_screenshot(None, move |picture| {
            *slot.borrow_mut() = Some(picture.unwrap());
        });
        self.wait_until(|| result.borrow().is_some());
        let picture = result.take().unwrap();
        (0..SIZE)
            .filter(|&y| (0..SIZE).any(|x| picture.get_pixel(x, y).0[..3] == [255, 0, 0]))
            .collect()
    }
}

#[test]
fn new_contents_are_not_selected() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page::default());
    let url = format!("data:text/html,{}", PAGE.replace('%', "%25").replace('#', "%23"));
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(Url::parse(&url).unwrap())
        .build();
    webview.show();
    let browser = Browser { servo, webview, page };
    browser.wait_until(|| browser.page.is_loaded.get());
    assert_eq!(browser.selected_rows(), Vec::<u32>::new());

    // (what is clicked, whether the mouse moves a little while pressed)
    for (y, moves) in [(50.0, false), (50.0, true), (130.0, false), (130.0, true)] {
        browser.text("reset()");
        browser.selected_rows();
        browser.button(MouseButtonAction::Down, 20.0, y);
        if moves {
            browser.move_to(28.0, y + 2.0);
            browser.button(MouseButtonAction::Up, 28.0, y + 2.0);
        } else {
            browser.button(MouseButtonAction::Up, 20.0, y);
        }
        let place = browser.text(
            "[getSelection().isCollapsed, getSelection().anchorNode?.id, getSelection().anchorOffset]",
        );
        println!("{y} {moves}: {place}");
        assert_eq!(browser.text("getSelection()"), "", "{y} {moves}: {place}");
        assert_eq!(browser.selected_rows(), Vec::<u32>::new(), "{y} {moves}: {place}");
    }

    // Text can still be selected with the mouse.
    browser.text("reset()");
    browser.selected_rows();
    let y: f32 = browser.text("last.getBoundingClientRect().top + 12").parse().unwrap();
    browser.button(MouseButtonAction::Down, 2.0, y);
    browser.button(MouseButtonAction::Up, 80.0, y);
    assert!(!browser.text("getSelection()").is_empty());
    let rows = browser.selected_rows();
    assert!(!rows.is_empty() && rows.iter().all(|&row| row as f32 > y - 13.0), "{rows:?}");
}
