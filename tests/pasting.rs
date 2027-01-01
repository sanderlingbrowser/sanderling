//! Pictures and files that the user pastes into a page. All in one test, because a process can have
//! only one Servo.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    ClipboardDelegate, ClipboardFilesRequest, Code, InputEvent, JSValue, Key, KeyState,
    KeyboardEvent, Location, Modifiers, Opts, Preferences, RgbaImage, Servo, ServoBuilder,
    SoftwareRenderingContext, StringRequest, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(90);

const PAGE: &str = r#"data:text/html,<!DOCTYPE html><title>loading</title>
<body contenteditable>old<script>
let last = "nothing";
document.addEventListener("paste", async event => {
    const { types, items, files } = event.clipboardData;
    const kinds = [...items].map(item => item.kind + " " + item.type + " " + (item.getAsFile()?.name ?? ""));
    const text = event.clipboardData.getData("text");
    const all = [...files];
    const parts = [types.join(), kinds.join(), text];
    for (const file of all) {
        parts.push(file.name, file.type, file.size > 0);
        if (file.type === "image/png") {
            const { width, height } = await createImageBitmap(file);
            parts.push(width + "x" + height);
        } else
            parts.push(await file.text());
    }
    last = parts.join("|");
});
addEventListener("load", () => {
    getSelection().selectAllChildren(document.body);
    document.title = "ready";
});
</script>"#;

#[derive(Default)]
struct Page {
    is_ready: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.is_ready.set(title.as_deref() == Some("ready"));
    }
}

#[derive(Default)]
struct Clipboard {
    text: RefCell<String>,
    picture: RefCell<Option<RgbaImage>>,
    files: RefCell<Vec<PathBuf>>,
    questions: Cell<usize>,
}

impl ClipboardDelegate for Clipboard {
    fn get_text(&self, _: WebView, request: StringRequest) {
        request.success(self.text.borrow().clone());
    }

    fn get_files(&self, _: WebView, request: ClipboardFilesRequest) {
        self.questions.set(self.questions.get() + 1);
        let files = self.files.take();
        match self.picture.take() {
            _ if !files.is_empty() => request.files(files),
            Some(picture) => request.picture(picture),
            None => {}
        }
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    clipboard: Rc<Clipboard>,
}

impl Browser {
    fn wait_until(&self, done: &dyn Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The browser gives files only to a page that looks within two seconds after the key. Without a
    /// graphics card the first pictures can take longer, and the page has to wait for the browser.
    fn wait_for_rest(&self) {
        let quick = Cell::new(0);
        self.wait_until(&|| {
            let started = Instant::now();
            self.servo.spin_event_loop();
            let is_quick = started.elapsed() < Duration::from_millis(100);
            quick.set(if is_quick { quick.get() + 1 } else { 0 });
            quick.get() > 200
        });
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
            Ok(JSValue::String(value)) => value,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn press(&self, key: &str) {
        let command = match cfg!(target_os = "macos") {
            true => Modifiers::META,
            false => Modifiers::CONTROL,
        };
        for state in [KeyState::Down, KeyState::Up] {
            self.webview.notify_input_event(InputEvent::Keyboard(
                KeyboardEvent::new_without_event(
                    state,
                    Key::Character(key.into()),
                    Code::Unidentified,
                    Location::Standard,
                    command,
                    false,
                    false,
                ),
            ));
        }
    }

    /// What the page got.
    fn paste(&self) -> String {
        self.evaluate("last = 'nothing'");
        self.wait_for_rest();
        self.press("v");
        self.wait_until(&|| self.evaluate("last") != "nothing");
        self.evaluate("last")
    }
}

#[test]
fn pages_get_pictures_and_files_that_are_pasted() {
    // As in the browser, pages are in another process, which gets only what it may have.
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(200, 200)).unwrap());
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_async_clipboard_enabled: true,
            dom_exec_command_enabled: true,
            ..Preferences::default()
        })
        .build();
    let clipboard = Rc::new(Clipboard::default());
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .clipboard_delegate(clipboard.clone())
        .url(Url::parse(PAGE).unwrap())
        .build();
    webview.show();
    webview.set_focused(true);
    let browser = Browser {
        servo,
        webview,
        clipboard: clipboard.clone(),
    };
    browser.wait_until(&|| page.is_ready.get());

    // A picture of the screen. The part for transparency is empty, as from some programs.
    *clipboard.picture.borrow_mut() = Some(RgbaImage::new(1920, 1080));
    assert_eq!(
        browser.paste(),
        "Files|file image/png image.png||image.png|image/png|true|1920x1080"
    );
    // The page did nothing with it, and what was selected is still there.
    assert_eq!(browser.evaluate("document.body.firstChild.data"), "old");

    // A picture with a text, as from a spreadsheet.
    *clipboard.text.borrow_mut() = "new".into();
    *clipboard.picture.borrow_mut() = Some(RgbaImage::new(3, 2));
    assert_eq!(
        browser.paste(),
        "text/plain,Files|string text/plain ,file image/png image.png|new|image.png|image/png|true|3x2"
    );

    // Files, whose paths the page does not learn. Folders are left out.
    let folder = std::env::temp_dir().join(format!("sanderling-pasting-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("notes.txt");
    fs::write(&file, "some notes").unwrap();
    *clipboard.text.borrow_mut() = file.display().to_string();
    *clipboard.files.borrow_mut() = vec![folder.clone(), file];
    assert_eq!(
        browser.paste(),
        "Files|file text/plain notes.txt||notes.txt|text/plain|true|some notes"
    );
    fs::remove_dir_all(&folder).unwrap();

    // Only a text.
    *clipboard.text.borrow_mut() = "text".into();
    assert_eq!(browser.paste(), "text/plain|string text/plain |text");

    // Without a paste, the page gets nothing.
    let questions = clipboard.questions.get();
    *clipboard.picture.borrow_mut() = Some(RgbaImage::new(3, 2));
    browser.evaluate("last = 'nothing'");
    browser.press("k");
    assert_eq!(browser.evaluate("document.execCommand('paste')"), "false");
    browser.evaluate(
        "navigator.clipboard.readText().then(text => last = text, () => last = 'refused')",
    );
    browser.wait_until(&|| browser.evaluate("last") != "nothing");
    assert_eq!(browser.evaluate("last"), "refused");
    assert_eq!(browser.clipboard.questions.get(), questions);
}
