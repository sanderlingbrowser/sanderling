//! Clicks and types in elements with `contenteditable`, which the text boxes of most chats are.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Code, CompositionEvent, CompositionState, DevicePoint, ImeEvent, InputEvent, InputEventId,
    InputEventResult, JSValue, Key, KeyState, KeyboardEvent, Location, Modifiers, MouseButton,
    MouseButtonAction, MouseButtonEvent, MouseMoveEvent, NamedKey, Preferences, RgbaImage, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const IS_MAC: bool = cfg!(target_os = "macos");
/// The key for shortcuts.
const COMMAND: Modifiers = if IS_MAC { Modifiers::META } else { Modifiers::CONTROL };
/// Moves and deletes by words.
const BY_WORD: Modifiers = if IS_MAC { Modifiers::ALT } else { Modifiers::CONTROL };

#[derive(Default)]
struct Page {
    is_ready: Cell<bool>,
    handled_inputs: Cell<usize>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.is_ready.set(title.as_deref() == Some("ready"));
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
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/rich_text.html");
        let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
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

    fn press_with(&self, modifiers: Modifiers, key: NamedKey) {
        self.key(Key::Named(key), modifiers);
    }

    fn control(&self, letter: &str) {
        self.key(Key::Character(letter.into()), COMMAND);
    }

    /// On a Mac, Cmd+Y belongs to the browser and not to text.
    fn redo(&self) {
        if IS_MAC {
            self.key(Key::Character("Z".into()), COMMAND | Modifiers::SHIFT);
        } else {
            self.control("y");
        }
    }

    fn type_text(&self, text: &str) {
        for character in text.chars() {
            self.key(Key::Character(character.to_string()), Modifiers::empty());
        }
    }

    fn compose(&self, state: CompositionState, text: &str) {
        self.send(InputEvent::Ime(ImeEvent::Composition(CompositionEvent {
            state,
            data: text.to_owned(),
        })));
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

    /// Where the caret is painted: the left edge and the upper end of the longest dark line.
    fn caret(&self, left: u32, top: u32, height: u32) -> Option<(u32, u32)> {
        let picture = self.picture();
        (left..left + 300).find_map(|x| {
            let is_dark = |y: u32| picture.get_pixel(x, y).0[..3].iter().all(|part| *part < 80);
            (top..top + height - 15)
                .find(|y| (*y..y + 15).all(is_dark))
                .map(|y| (x, y))
        })
    }
}

// Servo can only be started once in a process.
#[test]
fn rich_text_can_be_edited() {
    let browser = Browser::new();
    // There are two line breaks between paragraphs.
    let text = |id: &str| {
        browser
            .evaluate(&format!("{id}.innerText"))
            .replace("\n\n", "\n")
            .trim_end()
            .to_owned()
    };
    let html = |id: &str| browser.evaluate(&format!("{id}.innerHTML"));

    // A click below the empty paragraph.
    browser.click(200., 60.);
    assert_eq!(browser.evaluate("document.activeElement.id"), "paragraphs");
    let caret = browser.caret(20, 20, 72).expect("no caret");
    assert!(caret.0 < 23 && caret.1 < 30, "{caret:?}");

    browser.type_text("one two");
    assert_eq!(html("paragraphs"), "<p>one two</p>");
    assert!(browser.caret(60, 20, 24).is_some());
    assert_eq!(
        browser.evaluate("log.slice(0, 4).join(' ')"),
        "beforeinput|insertText|o|true|P:0 P:0 input|insertText|o|true| \
         beforeinput|insertText|n|true|o:1 o:1 input|insertText|n|true|"
    );

    // Paragraphs and lines.
    browser.press(NamedKey::Enter);
    assert!(browser.caret(20, 44, 24).is_some());
    browser.type_text("three");
    browser.press_with(Modifiers::SHIFT, NamedKey::Enter);
    browser.type_text("four");
    assert_eq!(html("paragraphs"), "<p>one two</p><p>three<br>four</p>");

    // Moving.
    browser.press(NamedKey::ArrowUp);
    browser.press(NamedKey::ArrowUp);
    browser.press(NamedKey::Home);
    assert_eq!(browser.evaluate("selected()"), "one two:0 one two:0");
    browser.press_with(BY_WORD, NamedKey::ArrowRight);
    assert_eq!(browser.evaluate("selected()"), "one two:4 one two:4");
    browser.press_with(Modifiers::SHIFT, NamedKey::End);
    assert_eq!(browser.evaluate("selected()"), "one two:4 one two:7");
    browser.type_text("2");
    assert_eq!(text("paragraphs"), "one 2\nthree\nfour");

    // Undo, one word at a time.
    browser.control("z");
    assert_eq!(text("paragraphs"), "one two\nthree\nfour");
    browser.redo();
    assert_eq!(text("paragraphs"), "one 2\nthree\nfour");

    // Joining paragraphs.
    browser.press_with(COMMAND, NamedKey::Home);
    browser.press(NamedKey::End);
    browser.press(NamedKey::Delete);
    assert_eq!(text("paragraphs"), "one 2three\nfour");
    browser.press_with(BY_WORD, NamedKey::Backspace);
    assert_eq!(text("paragraphs"), "one three\nfour");

    // An input method.
    browser.press_with(COMMAND, NamedKey::End);
    browser.evaluate("log.length = 0");
    browser.compose(CompositionState::Start, "");
    browser.compose(CompositionState::Update, "k");
    browser.compose(CompositionState::Update, "か");
    assert_eq!(text("paragraphs"), "one three\nfourか");
    browser.compose(CompositionState::End, "蚊");
    assert_eq!(text("paragraphs"), "one three\nfour蚊");
    assert_eq!(browser.evaluate("log.at(-1)"), "compositionend||蚊|true|");

    // What the window does with Option+E and E on a Mac: it empties the text and then says what it
    // has become. In a text field, and in an editor that puts nodes of its own in place.
    browser.evaluate(
        "document.body.insertAdjacentHTML('beforeend', `<input id=field value=a><p id=swapping contenteditable>b</p>`),
         heard = [], field.addEventListener('input', () => heard.push(field.value)),
         field.addEventListener('compositionend', () => heard.push('end ' + field.value)),
         swapping.addEventListener('input', event => { if (event.data == '´') return;
            swapping.replaceChildren(swapping.textContent); getSelection().selectAllChildren(swapping);
            getSelection().collapseToEnd(); })",
    );
    for (id, before) in [("field", "a"), ("swapping", "b")] {
        browser.evaluate(&format!("{id}.focus(), {id}.setSelectionRange?.(1, 1)"));
        browser.press(NamedKey::End);
        for _ in 0..2 {
            browser.compose(CompositionState::Start, "");
            browser.compose(CompositionState::Update, "´");
            browser.compose(CompositionState::Update, "");
            browser.compose(CompositionState::End, "é");
        }
        browser.type_text("c");
        let value = browser.evaluate(&format!("{id}.value ?? {id}.textContent"));
        assert_eq!(value, format!("{before}ééc"));
    }
    assert_eq!(
        browser.evaluate("heard.slice(0, 4).join()"),
        "a´,a,aé,end aé"
    );
    // One that ends with what it had, and one that is given up.
    browser.evaluate("field.focus(), field.select()");
    browser.compose(CompositionState::Start, "");
    browser.compose(CompositionState::Update, "か");
    browser.compose(CompositionState::End, "か");
    browser.compose(CompositionState::Start, "");
    browser.compose(CompositionState::Update, "k");
    browser.compose(CompositionState::Update, "");
    browser.compose(CompositionState::End, "");
    assert_eq!(browser.evaluate("field.value"), "か");
    browser.evaluate("field.remove(), swapping.remove()");

    // Selecting with the mouse, also from the empty space beside a line.
    browser.mouse(MouseButtonAction::Down, 310., 30.);
    browser.mouse(MouseButtonAction::Up, 5., 30.);
    assert_eq!(browser.evaluate("getSelection()"), "one three");
    browser.click(310., 30.);
    assert_eq!(browser.evaluate("getSelection().isCollapsed"), "true");

    // An element without anything in it.
    browser.click(100., 130.);
    assert_eq!(browser.evaluate("document.activeElement.id"), "empty");
    assert!(browser.caret(20, 112, 72).is_some());
    browser.type_text("a");
    browser.press(NamedKey::Backspace);
    browser.type_text("😀 b  c");
    assert_eq!(text("empty"), "😀 b  c");
    browser.control("a");
    browser.press(NamedKey::Backspace);
    assert_eq!(text("empty").trim(), "");
    assert_eq!(text("paragraphs"), "one three\nfour蚊");

    // Scripts use commands and move the selection.
    browser.evaluate("document.execCommand('insertText', false, 'one two')");
    browser.evaluate("getSelection().modify('extend', 'backward', 'word')");
    assert_eq!(browser.evaluate("getSelection()"), "two");
    browser.evaluate("document.execCommand('insertHTML', false, '<b>2</b>!')");
    assert_eq!(html("empty"), "one&nbsp;<b>2</b>!");
    assert_eq!(browser.evaluate("document.execCommand('undo')"), "true");
    assert_eq!(text("empty"), "one two");

    // A click in a box that was scrolled.
    browser.evaluate("paragraphs.style.cssText += '; min-height: 0; height: 30px; overflow: auto'");
    browser.evaluate("paragraphs.scrollTop = 24");
    // Beside the scroll bar, which is at the right.
    browser.click(290., 32.);
    assert_eq!(browser.evaluate("selected()"), "four蚊:5 four蚊:5");

    // An editor that prevents all changes and makes them itself.
    browser.click(100., 230.);
    browser.type_text("x");
    browser.type_text("y");
    assert_eq!(html("own"), "<p>XY</p>");
    assert!(browser.caret(25, 162, 24).is_some());

    // Enter where there is nothing yet, and lines end as in the text.
    browser.evaluate(
        "document.body.insertAdjacentHTML('beforeend',
            '<div><span id=line contenteditable style=\"white-space: pre-wrap\"></span></div>'),
        line.focus()",
    );
    browser.press(NamedKey::Enter);
    browser.type_text("a");
    let line = browser.evaluate("JSON.stringify(line.textContent)");
    assert!(line.starts_with(r#""\na"#), "{line}");

    // A simple box without a paragraph: Enter in the middle of a line, and keys for formats.
    browser.evaluate(
        "document.body.insertAdjacentHTML('beforeend', '<div id=box contenteditable></div>'),
        box.focus()",
    );
    browser.type_text("abcdef");
    for _ in 0..3 {
        browser.press(NamedKey::ArrowLeft);
    }
    browser.press(NamedKey::Enter);
    browser.type_text("x");
    assert_eq!(html("box"), "<div>abc</div><div>xdef</div>");
    browser.control("b");
    browser.type_text("y");
    browser.control("b");
    browser.type_text("z");
    assert_eq!(html("box"), "<div>abc</div><div>x<b>y</b>zdef</div>");

    // Backspace after a line break takes only that, for scripts too.
    browser.evaluate("box.innerHTML = 'foo<br>bar', getSelection().collapse(box.lastChild, 0)");
    browser.evaluate("document.execCommand('delete')");
    assert_eq!(text("box"), "foobar");

    // After two lines are joined, the text looks like the line before.
    browser.evaluate(
        "box.innerHTML = '<p><b>one</b></p><p>two</p>',
        getSelection().collapse(box.lastChild.firstChild, 0)",
    );
    browser.press(NamedKey::Backspace);
    browser.type_text("a");
    assert_eq!(html("box"), "<p><b>onea</b>two</p>");

    // What is typed after a link is not a part of it.
    browser.evaluate(
        "box.innerHTML = '<p><a href=\"#\">link</a></p>',
        getSelection().collapse(box.querySelector('a').firstChild, 4)",
    );
    browser.type_text(" ab");
    assert_eq!(browser.evaluate("box.querySelector('a').textContent"), "link");
    assert_eq!(text("box"), "link ab");

    // The commands of a toolbar.
    browser.evaluate(
        "box.innerHTML = '<p>one</p><p>two</p>', getSelection().selectAllChildren(box)",
    );
    let command = |name: &str, value: &str| {
        let script = format!("document.execCommand('{name}', false, '{value}')");
        assert_eq!(browser.evaluate(&script), "true", "{name}");
    };
    command("insertUnorderedList", "");
    assert_eq!(html("box"), "<ul><li>one</li><li>two</li></ul>");
    assert_eq!(
        browser.evaluate("document.queryCommandState('insertUnorderedList')"),
        "true"
    );
    command("insertOrderedList", "");
    assert_eq!(html("box"), "<ol><li>one</li><li>two</li></ol>");
    browser.evaluate("box.innerHTML = '<p>one</p>', getSelection().selectAllChildren(box)");
    command("formatBlock", "h2");
    assert_eq!(html("box"), "<h2>one</h2>");
    assert_eq!(
        browser.evaluate("document.queryCommandValue('formatBlock')"),
        "h2"
    );
    command("justifyCenter", "");
    assert_eq!(
        browser.evaluate("getComputedStyle(box.firstElementChild).textAlign"),
        "center"
    );

    // Undo in ordinary text fields, word by word.
    browser.evaluate(
        "document.body.insertAdjacentHTML('beforeend', '<textarea id=area></textarea>'),
        window.kinds = [],
        area.addEventListener('input', event => kinds.push(event.inputType)),
        area.focus()",
    );
    let value = || browser.evaluate("area.value");
    browser.type_text("one two");
    browser.press(NamedKey::Backspace);
    browser.press(NamedKey::Backspace);
    assert_eq!(value(), "one t");
    browser.control("z");
    assert_eq!(value(), "one two");
    browser.control("z");
    assert_eq!(value(), "one ");
    browser.control("z");
    assert_eq!(value(), "");
    browser.control("z");
    assert_eq!(value(), "");
    browser.redo();
    browser.redo();
    assert_eq!(value(), "one two");
    assert_eq!(browser.evaluate("kinds.at(-1)"), "historyRedo");
    browser.control("a");
    browser.type_text("x");
    browser.control("z");
    assert_eq!(value(), "one two");
    assert_eq!(
        browser.evaluate("area.selectionStart + ' ' + area.selectionEnd"),
        "0 7"
    );
    // Another text from the page ends what can be undone.
    browser.evaluate("area.value = 'new'");
    browser.control("z");
    assert_eq!(value(), "new");

    // A whole document that is edited, in a frame as in older editors, without a click.
    browser.evaluate(
        "document.body.insertAdjacentHTML('beforeend', '<iframe id=frame></iframe>'),
        frame.contentDocument.designMode = 'on',
        frame.contentWindow.focus()",
    );
    browser.type_text("in");
    browser.control("b");
    browser.type_text("side");
    assert_eq!(
        browser.evaluate("frame.contentDocument.body.innerHTML"),
        "in<b>side</b>"
    );
    assert_eq!(browser.evaluate("frame.contentDocument.designMode"), "on");
}
