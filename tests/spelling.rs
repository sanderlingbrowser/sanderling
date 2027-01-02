//! Writes misspelled words into text fields, looks for the lines below them, and corrects them.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::spelling::SpellingAnswer;
use servo::{
    Code, ContextMenu, DevicePoint, EmbedderControl, GenericCallback, InputEvent, InputEventId,
    InputEventResult, JSValue, Key, KeyState, KeyboardEvent, Location, Modifiers, MouseButton,
    MouseButtonAction, MouseButtonEvent, MouseMoveEvent, NamedKey, Preferences, RgbaImage, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Page {
    is_ready: Cell<bool>,
    handled_inputs: Cell<usize>,
    /// The words that the page has asked about.
    asked: RefCell<Vec<String>>,
    is_off: Cell<bool>,
    own_words: RefCell<Vec<String>>,
    menu: RefCell<Option<ContextMenu>>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.is_ready.set(title.as_deref() == Some("ready"));
    }

    fn check_spelling(
        &self,
        _: WebView,
        words: Vec<String>,
        answer: GenericCallback<SpellingAnswer>,
    ) {
        let is_wrong = |word: &String| {
            ["wrold", "teh", "pasword"].contains(&&**word)
                && !self.own_words.borrow().contains(word)
        };
        let _ = answer.send(match self.is_off.get() {
            true => SpellingAnswer::Off,
            false => SpellingAnswer::Misspelled(words.iter().map(is_wrong).collect()),
        });
        self.asked.borrow_mut().extend(words);
    }

    fn show_embedder_control(&self, _: WebView, control: EmbedderControl) {
        if let EmbedderControl::ContextMenu(menu) = control {
            *self.menu.borrow_mut() = Some(menu);
        }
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
    fn new() -> Self {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/spelling.html");
        let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 460)).unwrap());
        let preferences = Preferences {
            dom_composition_event_enabled: true,
            dom_exec_command_enabled: true,
            // The caret does not blink.
            editing_caret_blink_time: 0,
            ..Default::default()
        };
        let servo = ServoBuilder::default().preferences(preferences).build();
        let page = Rc::new(Page::default());
        let webview = WebViewBuilder::new(&servo, context)
            .delegate(page.clone())
            .url(Url::from_file_path(file).unwrap())
            .build();
        webview.show();
        let browser = Self {
            servo,
            webview,
            page,
        };
        browser.wait_until(&|| browser.page.is_ready.get());
        browser.webview.set_focused(true);
        // Clicks go to what has been painted.
        browser.picture();
        browser
    }

    #[track_caller]
    fn wait_until(&self, done: &dyn Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn send(&self, event: InputEvent) {
        let handled_inputs = self.page.handled_inputs.get();
        self.webview.notify_input_event(event);
        self.wait_until(&|| self.page.handled_inputs.get() > handled_inputs);
    }

    fn mouse(&self, action: MouseButtonAction, x: f32, y: f32) {
        let point = DevicePoint::new(x, y).into();
        self.send(InputEvent::MouseMove(MouseMoveEvent::new(point)));
        self.send(InputEvent::MouseButton(MouseButtonEvent::new(
            action,
            MouseButton::Primary,
            point,
        )));
    }

    fn right_click(&self, x: f32, y: f32) -> ContextMenu {
        self.page.menu.take();
        let point = DevicePoint::new(x, y).into();
        self.send(InputEvent::MouseMove(MouseMoveEvent::new(point)));
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            let button = MouseButton::Secondary;
            self.send(InputEvent::MouseButton(MouseButtonEvent::new(
                action, button, point,
            )));
        }
        self.wait_until(&|| self.page.menu.borrow().is_some());
        self.page.menu.take().unwrap()
    }

    /// Where there is a red line in a band of the page: its left and its right end.
    fn red(&self, top: u32) -> Option<(u32, u32)> {
        let picture = self.picture();
        let is_red = |x: &u32| {
            (top..top + 40).any(|y| {
                let [red, green, blue, _] = picture.get_pixel(*x, y).0;
                red > 200 && green < 130 && blue < 130
            })
        };
        let first = (0..picture.width()).find(is_red)?;
        Some((first, (0..picture.width()).rfind(is_red)?))
    }

    /// The answers of the browser take a moment.
    #[track_caller]
    fn wait_for_red(&self, top: u32, is_there: bool) {
        let deadline = Instant::now() + TIMEOUT;
        while self.red(top).is_some() != is_there {
            assert!(
                Instant::now() < deadline,
                "red at {top}: expected {is_there}"
            );
            self.servo.spin_event_loop();
        }
    }

    fn click(&self, x: f32, y: f32) {
        self.mouse(MouseButtonAction::Down, x, y);
        self.mouse(MouseButtonAction::Up, x, y);
    }

    fn key(&self, key: Key, modifiers: Modifiers) {
        for state in [KeyState::Down, KeyState::Up] {
            self.send(InputEvent::Keyboard(KeyboardEvent::new_without_event(
                state,
                key.clone(),
                Code::Unidentified,
                Location::Standard,
                modifiers,
                false,
                false,
            )));
        }
    }

    fn press(&self, key: NamedKey) {
        self.key(Key::Named(key), Modifiers::empty());
    }

    fn type_text(&self, text: &str) {
        for character in text.chars() {
            self.key(Key::Character(character.to_string()), Modifiers::empty());
        }
    }

    fn evaluate(&self, script: &str) -> String {
        let result = Rc::new(RefCell::new(None));
        let result_in_callback = result.clone();
        self.webview
            .evaluate_javascript(format!("String({script})"), move |value| {
                *result_in_callback.borrow_mut() = Some(value);
            });
        self.wait_until(&|| result.borrow().is_some());
        match result.take().unwrap() {
            Ok(JSValue::String(value)) => value.replace('\u{a0}', " "),
            other => panic!("{script}: {other:?}"),
        }
    }

    fn picture(&self) -> RgbaImage {
        let picture = Rc::new(RefCell::new(None));
        let result = picture.clone();
        self.webview
            .take_screenshot(None, move |picture| *result.borrow_mut() = Some(picture));
        self.wait_until(&|| picture.borrow().is_some());
        picture.take().unwrap().unwrap()
    }
}

// Servo can only be started once in a process.
#[test]
fn misspelled_words_are_marked_and_corrected() {
    let browser = Browser::new();
    let asked = |word: &str| {
        browser
            .page
            .asked
            .borrow()
            .iter()
            .any(|other| other == word)
    };

    // A word has no line while it is written, and is not even looked up.
    browser.click(100., 40.);
    browser.type_text("hello wrold");
    browser.wait_until(&|| asked("hello"));
    assert!(!asked("wrold"));
    assert_eq!(browser.red(20), None);
    browser.type_text(" ");
    browser.wait_for_red(20, true);
    let (left, right) = browser.red(20).unwrap();
    assert!(
        (50..80).contains(&left) && (85..120).contains(&right),
        "{left} to {right}"
    );
    // It moves along with the word.
    browser.press(NamedKey::Home);
    browser.type_text("oh ");
    assert!(browser.red(20).unwrap().0 > left + 10);
    // Each word is looked up once.
    let times = browser
        .page
        .asked
        .borrow()
        .iter()
        .filter(|word| *word == "wrold")
        .count();
    assert_eq!(times, 1);

    // The menu knows the word, and can correct it.
    let menu = browser.right_click(left as f32 + 40., 36.);
    assert_eq!(menu.element_info().misspelled.as_deref(), Some("wrold"));
    menu.correct_spelling("world".into());
    browser.wait_until(&|| browser.evaluate("area.value") == "oh hello world ");
    assert_eq!(
        browser.evaluate("log.join()"),
        "beforeinput|world||area,input|world||area"
    );
    browser.wait_for_red(20, false);
    assert_eq!(
        browser
            .right_click(left as f32 + 40., 36.)
            .element_info()
            .misspelled,
        None
    );

    // In a field with one line, and after a script has changed it.
    browser.click(100., 100.);
    browser.type_text("teh end");
    browser.wait_for_red(80, true);
    browser.evaluate("line.value = 'the end'");
    browser.wait_for_red(80, false);

    // In rich text, with the event that editors need.
    browser.click(100., 160.);
    browser.type_text("say wrold now");
    browser.wait_for_red(140, true);
    let (left, _) = browser.red(140).unwrap();
    browser.evaluate("log.length = 0");
    let menu = browser.right_click(left as f32 + 10., 156.);
    assert_eq!(menu.element_info().misspelled.as_deref(), Some("wrold"));
    menu.correct_spelling("world".into());
    browser.wait_until(&|| browser.evaluate("rich.innerText").trim() == "say world now");
    assert_eq!(
        browser.evaluate("log.join()"),
        "beforeinput||world|rich,input||world|rich"
    );
    browser.wait_for_red(140, false);
    // A word in two elements is not two words.
    browser
        .evaluate(r#"rich.innerHTML = '<p style="margin: 0">a<b>teh</b>ist and teh end</p>', 1"#);
    browser.wait_for_red(140, true);
    assert!(browser.red(140).unwrap().0 > 70);

    // What the browser is never asked about.
    for (y, word) in [
        (220., "teh"),
        (280., "pasword"),
        (340., "mispeled"),
        (400., "falsch"),
    ] {
        browser.page.asked.borrow_mut().clear();
        browser.click(100., y);
        browser.type_text(&format!("{word} and"));
        assert_eq!(browser.red(y as u32 - 20), None);
        assert!(
            browser.page.asked.borrow().is_empty(),
            "{y}: {:?}",
            browser.page.asked
        );
    }
    // A password that is shown stays one.
    browser.evaluate("secret.type = 'text', secret.focus(), 1");
    browser.click(100., 280.);
    browser.type_text(" teh end");
    browser.picture();
    assert!(browser.page.asked.borrow().is_empty());

    // The user adds the word to their own, and then turns all of this off and on.
    browser.page.own_words.borrow_mut().push("teh".into());
    browser.servo.spelling_changed();
    browser.evaluate("rich.focus()");
    browser.wait_for_red(140, false);
    browser.page.own_words.borrow_mut().clear();
    browser.servo.spelling_changed();
    browser.wait_for_red(140, true);
    browser.page.is_off.set(true);
    browser.servo.spelling_changed();
    browser.wait_for_red(140, false);
}
