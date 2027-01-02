//! Scroll bars: how they look, and what the mouse does with them. One test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, LoadStatus, MouseButton,
    MouseButtonAction, MouseButtonEvent, MouseMoveEvent, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 600;

/// Boxes of 150 x 100 in three columns. What is in them is three times as high.
const PAGE: &str = r##"<!DOCTYPE html>
<style>
  body { margin: 0; height: 2400px }
  .box { position: absolute; box-sizing: border-box; width: 150px; height: 100px; overflow: auto; border: 0; padding: 0; margin: 0 }
  .box > div { height: 300px }
  .b { left: 170px } .c { left: 340px }
  .r2 { top: 120px } .r3 { top: 240px } .r4 { top: 360px } .r5 { top: 480px }
  #none { scrollbar-width: none }
  #thin { scrollbar-width: thin }
  #colored { scrollbar-color: #f00 #00f }
  #hidden::-webkit-scrollbar { display: none }
  #own::-webkit-scrollbar { width: 20px }
  #own::-webkit-scrollbar:horizontal { display: none }
  #own::-webkit-scrollbar-track { background: #ff0 }
  #own::-webkit-scrollbar-thumb { background: #080; border-radius: 4px }
  #own::-webkit-scrollbar-thumb:hover { background: #00f }
  #own::-webkit-scrollbar-thumb:active { background: #f0f }
  #late::-webkit-scrollbar { width: 10px }
  #late::-webkit-scrollbar-thumb { background: #0000 }
  #late:hover::-webkit-scrollbar-thumb { background: #f00 }
  #menu { position: absolute; left: 100px; width: 60px; height: 40px; background: #0ff }
  #lifted { position: relative; z-index: 5; background: #cfc }
  textarea { resize: none; white-space: pre }
</style>
<div class="box" id="plain"><div></div></div>
<div class="box b" id="none"><div></div></div>
<div class="box c" id="thin"><div></div></div>
<div class="box r2" id="colored"><div></div></div>
<div class="box b r2" id="hidden"><div></div></div>
<div class="box c r2" id="own"><div style="width: 300px"></div></div>
<div class="box r3" id="late"><div></div></div>
<div class="box b r3" id="flat"><div style="height: 90px; width: 300px"></div></div>
<div class="box c r3" id="rtl" dir="rtl"><div></div></div>
<div class="box r4" id="below"><div></div></div><div class="r4" id="menu"></div>
<div class="box b r4" id="over"><div id="lifted"></div></div>
<textarea class="box c r4" id="area"></textarea>
<iframe class="box r5" id="frame"></iframe>
<div class="box b r5" id="fits"><div style="height: 100px"></div></div>
<script>
  area.value = "a\n".repeat(60);
  frame.srcdoc = `<body style="margin: 0; height: 300px">`;
  let heard = [];
  for (const name of ["mousemove", "mousedown", "mouseup", "click"]) {
    addEventListener(name, (event) => heard.push(name + " " + event.target.id), true);
  }
</script>"##;

struct Page {
    context: Rc<SoftwareRenderingContext>,
    is_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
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
            if Instant::now() > deadline {
                self.keep_picture("failed");
                panic!("timed out: {what}");
            }
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn spin_for(&self, milliseconds: u64) {
        let end = Instant::now() + Duration::from_millis(milliseconds);
        self.wait_until("time", || Instant::now() >= end);
    }

    /// For looking at it: `SCROLL_BAR_PICTURES` names a folder.
    fn keep_picture(&self, name: &str) {
        if let Some(folder) = std::env::var_os("SCROLL_BAR_PICTURES") {
            let window = DeviceIntRect::from_size(DeviceIntSize::splat(SIZE as i32));
            let picture = self.page.context.read_to_image(window).unwrap();
            let path = std::path::Path::new(&folder).join(format!("{name}.png"));
            picture.save(path).unwrap();
        }
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let window = DeviceIntRect::from_size(DeviceIntSize::splat(SIZE as i32));
        let picture = self.page.context.read_to_image(window).unwrap();
        let [r, g, b, _] = picture.get_pixel(x, y).0;
        [r, g, b]
    }

    fn wait_for_pixel(&self, what: &str, x: u32, y: u32, color: [u8; 3]) {
        self.wait_until(what, || {
            let is = self.pixel(x, y);
            is.iter().zip(&color).all(|(a, b)| a.abs_diff(*b) < 4)
        });
    }

    fn text(&self, script: &str) -> String {
        let answer = Rc::new(RefCell::new(None));
        let slot = answer.clone();
        let script = format!("String({script})");
        self.webview.evaluate_javascript(script, move |result| {
            *slot.borrow_mut() = Some(result);
        });
        self.wait_until("script", || answer.borrow().is_some());
        match answer.take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{other:?}"),
        }
    }

    fn number(&self, script: &str) -> f32 {
        self.text(script).parse().unwrap()
    }

    fn wait_for_number(&self, script: &str, number: f32) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let is = self.number(script);
            if (is - number).abs() <= 2.0 {
                return;
            }
            assert!(Instant::now() < deadline, "{script} is {is}, not {number}");
            self.spin_for(10);
        }
    }

    fn move_to(&self, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point)));
    }

    fn button(&self, action: MouseButtonAction, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
        self.webview
            .notify_input_event(InputEvent::MouseButton(event));
    }

    fn press(&self, x: f32, y: f32) {
        self.move_to(x, y);
        self.button(MouseButtonAction::Down, x, y);
        self.spin_for(50);
    }

    fn drag(&self, from: (f32, f32), to: (f32, f32)) {
        self.press(from.0, from.1);
        self.move_to(to.0, to.1);
        self.spin_for(50);
        self.button(MouseButtonAction::Up, to.0, to.1);
    }

    fn click(&self, x: f32, y: f32) {
        self.press(x, y);
        self.button(MouseButtonAction::Up, x, y);
    }
}

const WHITE: [u8; 3] = [255; 3];
const RESTING: [u8; 3] = [178; 3];
const HOVERED: [u8; 3] = [149; 3];
const PRESSED: [u8; 3] = [128; 3];
const FAINT: [u8; 3] = [236; 3];

#[test]
fn scroll_bars() {
    // The browser's own settings, as `scrollbar-width` needs one of them.
    let preferences = sanderling::engine::preferences(false);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    let servo = ServoBuilder::default().preferences(preferences).build();
    let page = Rc::new(Page {
        context: context.clone(),
        is_loaded: Cell::new(false),
    });
    let mut url = Url::parse("data:text/html,").unwrap();
    let text: String = url::form_urlencoded::byte_serialize(PAGE.as_bytes()).collect();
    url.set_path(&format!("text/html,{}", text.replace('+', "%20")));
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
    browser.wait_until("loaded", || browser.page.is_loaded.get());

    // While the mouse is elsewhere: a narrow thumb, and no track.
    browser.wait_for_pixel("page", 596, 20, RESTING);
    browser.wait_for_pixel("box", 146, 15, RESTING);
    browser.wait_for_pixel("thin", 486, 15, RESTING);
    browser.wait_for_pixel("scrollbar-color", 146, 135, [255, 0, 0]);
    browser.wait_for_pixel("own thumb", 480, 135, [0, 136, 0]);
    browser.wait_for_pixel("horizontal", 185, 336, RESTING);
    browser.wait_for_pixel("right to left", 344, 255, RESTING);
    browser.wait_for_pixel("text area", 486, 375, RESTING);
    browser.wait_for_pixel("frame", 146, 495, RESTING);
    browser.keep_picture("resting");
    for (what, x, y) in [
        ("beside the thumb", 596, 400),
        ("beside the narrow thumb", 141, 15),
        ("scrollbar-width: none", 316, 15),
        ("hidden by the page", 316, 135),
        ("only one direction hidden", 350, 210),
        ("thumb without color", 146, 255),
        ("nothing to scroll", 316, 495),
        ("not vertical", 316, 255),
    ] {
        assert_eq!(browser.pixel(x, y), WHITE, "{what}");
    }
    // What lies on top hides a bar, and what scrolls does not.
    assert_eq!(browser.pixel(146, 375), [0, 255, 255]);
    assert_ne!(browser.pixel(316, 375), [204, 255, 204]);

    // Scripts and bars take no notice of each other.
    assert_eq!(browser.number("plain.clientWidth"), 150.0);
    browser.text("plain.scrollTop = 200");
    browser.wait_for_pixel("moved by a script", 146, 85, RESTING);
    browser.wait_for_pixel("moved by a script", 146, 15, WHITE);
    browser.text("plain.scrollTop = 0");
    browser.wait_for_pixel("moved back", 146, 15, RESTING);

    // Below the mouse, bars are wide and have a track.
    browser.move_to(141.0, 60.0);
    browser.wait_for_pixel("wide", 141, 15, HOVERED);
    browser.wait_for_pixel("track", 141, 60, FAINT);
    browser.move_to(490.0, 200.0);
    // The mouse is beside this bar, and on the next one.
    browser.wait_for_pixel("no longer wide", 141, 15, WHITE);
    browser.move_to(480.0, 200.0);
    browser.wait_for_pixel("own thumb, :hover", 480, 135, [0, 0, 255]);
    browser.wait_for_pixel("own track", 480, 200, [255, 255, 0]);
    browser.move_to(141.0, 200.0);
    browser.wait_for_pixel("scrollbar-color, track", 141, 200, [0, 0, 255]);
    browser.move_to(50.0, 260.0);
    browser.wait_for_pixel("element:hover", 145, 255, [255, 0, 0]);
    browser.keep_picture("hovered");
    browser.move_to(50.0, 220.0);
    browser.wait_for_pixel("no element:hover", 145, 255, WHITE);

    // Thumbs that are dragged, also when the mouse leaves the bar and the page.
    browser.spin_for(100);
    browser.text("heard = []");
    browser.press(146.0, 15.0);
    browser.wait_for_pixel("pressed", 146, 15, PRESSED);
    browser.move_to(300.0, 47.0);
    browser.wait_for_number("plain.scrollTop", 100.0);
    browser.move_to(300.0, -200.0);
    browser.wait_for_number("plain.scrollTop", 0.0);
    browser.move_to(700.0, 900.0);
    browser.wait_for_number("plain.scrollTop", 200.0);
    browser.button(MouseButtonAction::Up, 700.0, 900.0);
    assert_eq!(browser.number("scrollY"), 0.0);
    // The page hears nothing of it.
    assert_eq!(browser.text("heard.join()"), "");
    // And then it hears of the mouse again.
    browser.move_to(50.0, 50.0);
    browser.wait_until("page hears", || browser.text("heard.length > 0") == "true");
    assert_eq!(browser.number("plain.scrollTop"), 200.0);

    browser.press(480.0, 135.0);
    browser.wait_for_pixel("own thumb, :active", 480, 135, [255, 0, 255]);
    browser.button(MouseButtonAction::Up, 480.0, 135.0);
    browser.drag((190.0, 334.0), (500.0, 334.0));
    browser.wait_for_number("flat.scrollLeft", 150.0);
    browser.drag((346.0, 255.0), (346.0, 500.0));
    browser.wait_for_number("rtl.scrollTop", 200.0);
    browser.drag((486.0, 375.0), (486.0, 600.0));
    browser.wait_for_number("area.scrollTop - area.scrollHeight + 100", 0.0);
    browser.drag((146.0, 495.0), (146.0, 590.0));
    browser.wait_for_number("frame.contentWindow.scrollY", 200.0);

    // A click beside the thumb scrolls by a page, and holding the button goes on until there.
    browser.text("plain.scrollTop = 0");
    browser.wait_for_pixel("moved back again", 146, 15, RESTING);
    browser.click(146.0, 90.0);
    browser.wait_until("a page further", || {
        browser.number("plain.scrollTop") > 80.0
    });
    browser.spin_for(700);
    assert!(browser.number("plain.scrollTop") < 101.0);
    browser.press(146.0, 95.0);
    browser.wait_for_number("plain.scrollTop", 200.0);
    browser.button(MouseButtonAction::Up, 146.0, 95.0);
    browser.click(146.0, 5.0);
    browser.wait_until("a page back", || browser.number("plain.scrollTop") < 120.0);

    // A menu on top of a bar gets its clicks.
    browser.spin_for(100);
    browser.text("heard = []");
    browser.click(146.0, 375.0);
    browser.wait_until("menu", || {
        browser.text("heard.includes('click menu')") == "true"
    });
    // A selection or a drag that began on the page goes on over a bar.
    browser.text("heard = []");
    browser.press(30.0, 440.0);
    browser.move_to(146.0, 440.0);
    browser.button(MouseButtonAction::Up, 146.0, 440.0);
    browser.wait_until("button up", || {
        browser.text("heard.some((event) => event.startsWith('mouseup'))") == "true"
    });
    assert_eq!(browser.number("below.scrollTop"), 0.0);

    // Styles that change later count.
    browser.text("hidden.id = 'shown'");
    browser.wait_for_pixel("shown later", 316, 135, RESTING);
    browser.text("document.documentElement.style.scrollbarColor = '#0f0 #000'");
    browser.wait_for_pixel("page, other color", 596, 20, [0, 255, 0]);

    // The page itself, last because everything moves.
    browser.drag((594.0, 20.0), (594.0, 700.0));
    browser.wait_for_number("scrollY", 1800.0);
    browser.wait_for_pixel("at the end", 596, 590, [0, 255, 0]);
    browser.text("document.documentElement.style.scrollbarWidth = 'none'");
    browser.wait_for_pixel("page without a bar", 596, 590, WHITE);
}
