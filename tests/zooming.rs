//! Pages at 200 % and 400 % in a window of 1280 pixels, as for people who see little: a page that can
//! be narrow has to fit without scrolling sideways, as WCAG 1.4.4, 1.4.10 and 1.4.12 want it. One
//! test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Code, DevicePoint, InputEvent, InputEventId, InputEventResult, JSValue, Key, KeyState,
    KeyboardEvent, LoadStatus, Location, Modifiers, MouseButton, MouseButtonAction,
    MouseButtonEvent, NamedKey, Opts, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const PAGE: &str = r##"<!DOCTYPE html><meta charset=utf-8>
<meta name=viewport content="width=device-width, initial-scale=1">
<style>
  * { box-sizing: border-box }
  html { scroll-padding-top: 50px }
  body { margin: 0; font: 16px/1.5 sans-serif }
  header { position: sticky; top: 0; height: 40px; background: #eee }
  main { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 250px), 1fr)) }
  article { border: 1px solid; padding: 8px }
  input { max-width: 100% }
  #half { width: 50vw }
  #rems { width: 10rem }
  aside { display: none }
  @media (max-width: 400px) { aside { display: block } }
  #corner { position: fixed; right: 0; bottom: 0; width: 100px; height: 40px }
</style>
<header>Bar</header><main></main><p id=half>half</p><p id=rems>rems</p><aside>narrow</aside>
<button id=corner onclick="clicks++">click</button>
<script>
  let clicks = 0;
  for (let i = 0; i < 8; i++) {
    document.querySelector("main").innerHTML += `<article><h2>Title ${i}</h2><p>Lorem ipsum dolor sit
      amet consectetur adipiscing elit sed do eiusmod</p><a href="#">Read more</a> <input></article>`;
  }
  const columns = () => new Set([...document.querySelectorAll("article")]
    .map((article) => article.offsetLeft)).size;
  const layout = () => [innerWidth, innerHeight, devicePixelRatio, columns(), half.offsetWidth,
    rems.offsetWidth, document.querySelector("aside").offsetWidth > 0,
    matchMedia("(max-width: 640px)").matches, document.documentElement.scrollWidth].join();
  const isFocusSeen = () => {
    if (document.activeElement === document.body) return true;
    const { top, right, bottom, left } = document.activeElement.getBoundingClientRect();
    const bar = document.activeElement.id ? 0 : 40;
    return top >= bar && left >= 0 && right <= innerWidth && bottom <= innerHeight;
  };
  const spaceText = () => document.head.insertAdjacentHTML("beforeend", `<style>
    * { line-height: 1.5 !important; letter-spacing: .12em !important; word-spacing: .16em !important }
    p { margin-bottom: 2em !important }</style>`);
  const cutOff = () => [...document.querySelectorAll("article, p, h2, a")].filter((element) =>
    element.clientWidth && (element.scrollWidth > element.clientWidth + 1 ||
      element.scrollHeight > element.clientHeight + 1)).length;
</script>"##;

/// The zoom, and what `layout` says then.
const ZOOMS: [(f32, &str); 4] = [
    (1.0, "1280,800,1,5,640,160,false,false,1280"),
    (2.0, "640,400,2,2,320,160,false,true,640"),
    (4.0, "320,200,4,1,160,160,true,true,320"),
    (5.0, "256,160,5,1,128,160,true,true,256"),
];

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
    handled: Cell<usize>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_input_event_handled(&self, _: WebView, _: InputEventId, _: InputEventResult) {
        self.handled.set(self.handled.get() + 1);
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
        self.wait_until(script, || answer.borrow().is_some());
        match answer.take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn wait_for(&self, script: &str, expected: &str, zoom: f32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let answer = self.text(script);
            if answer == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{script} at {zoom}: {answer} and not {expected}"
            );
        }
    }

    fn send(&self, event: InputEvent) {
        let before = self.page.handled.get();
        self.webview.notify_input_event(event);
        self.wait_until("an event", || self.page.handled.get() > before);
    }

    fn press_tab(&self) {
        for state in [KeyState::Down, KeyState::Up] {
            self.send(InputEvent::Keyboard(KeyboardEvent::new_without_event(
                state,
                Key::Named(NamedKey::Tab),
                Code::Tab,
                Location::Standard,
                Modifiers::empty(),
                false,
                false,
            )));
        }
    }
}

#[test]
fn zoomed_pages_fit() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(1280, 800)).unwrap());
    // Page processes with `SANDERLING_PROCESSES`, and the browser as `SANDERLING_CONTENT_PROGRAM`.
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: std::env::var_os("SANDERLING_PROCESSES").is_some(),
            ..Opts::default()
        })
        .preferences(sanderling::engine::preferences(false))
        .build();
    // Those who see little often switch off animations as well.
    servo::REDUCES_MOTION.store(true, std::sync::atomic::Ordering::Relaxed);
    let page = Rc::new(Page::default());
    let mut url = Url::parse("data:text/html,").unwrap();
    let html = PAGE.replace('%', "%25").replace('#', "%23");
    url.set_path(&format!("text/html,{}", html.replace('?', "%3F")));
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(url)
        .build();
    webview.show();
    let browser = Browser {
        servo,
        webview,
        page,
    };
    browser.wait_until("loading", || browser.page.is_loaded.get());

    let reduces = "matchMedia('(prefers-reduced-motion: reduce)').matches";
    browser.wait_for(reduces, "true", 1.0);

    for (zoom, layout) in ZOOMS {
        browser.webview.set_page_zoom(zoom);
        browser.wait_for("layout()", layout, zoom);

        // The button is in the corner of the window at any zoom.
        browser.text("clicks = 0");
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            let point = DevicePoint::new(1280.0 - 50.0 * zoom, 800.0 - 20.0 * zoom).into();
            let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
            browser.send(InputEvent::MouseButton(event));
        }
        browser.wait_for("clicks", "1", zoom);

        // Past the button is the end of the page, and then its start comes.
        for _ in 0..12 {
            browser.press_tab();
            browser.wait_for("isFocusSeen()", "true", zoom);
        }
        browser.text("document.activeElement.blur()");
    }

    // More space in the text, at 400 %.
    browser.webview.set_page_zoom(4.0);
    browser.wait_for("innerWidth", "320", 4.0);
    browser.text("spaceText()");
    browser.wait_for("cutOff()", "0", 4.0);
    browser.wait_for("document.documentElement.scrollWidth", "320", 4.0);
}
