//! Pictures and files that the user pastes into a page. All in one test, because a process can have
//! only one Servo.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::Read;
use std::net::TcpListener;
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    ClipboardDelegate, ClipboardFilesRequest, ClipboardWriteRequest, Code, InputEvent, JSValue, Key, KeyState,
    KeyboardEvent, Location, Modifiers, Opts, Preferences, RgbaImage, Servo, ServoBuilder,
    SoftwareRenderingContext, StringRequest, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(15);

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

const RICH_PAGE: &str = r#"data:text/html,<!DOCTYPE html><title>loading</title>
<body><div id=box contenteditable></div><script>
let hasRun = false, inputs = 0, raw, told, ownCopy = false;
const done = () => hasRun = true;
document.execCommand("defaultParagraphSeparator", false, "p");
function prepare(html) {
    inputs = 0;
    box.innerHTML = html;
    box.focus();
    const range = document.createRange();
    for (const [bracket, side] of [["[", "setStart"], ["]", "setEnd"]]) {
        const texts = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
        while (texts.nextNode()) {
            const text = texts.currentNode, place = text.data.indexOf(bracket);
            if (place < 0)
                continue;
            text.deleteData(place, 1);
            if (text.data)
                range[side](text, place);
            else {
                range[side](text.parentNode, [...text.parentNode.childNodes].indexOf(text));
                text.remove();
            }
            break;
        }
    }
    getSelection().setBaseAndExtent(
        range.startContainer, range.startOffset, range.endContainer, range.endOffset);
}
function shown() {
    const range = getSelection().getRangeAt(0).cloneRange();
    const mark = document.createComment("");
    range.insertNode(mark);
    const html = box.innerHTML.replace("<!---->", "|");
    mark.remove();
    box.normalize();
    return html;
}
box.addEventListener("paste", event => raw = event.clipboardData.getData("text/html"));
box.addEventListener("input", event => {
    inputs++;
    const data = event.dataTransfer;
    if (data)
        told = [event.inputType, data.getData("text/plain"), data.getData("text/html")].join(" ");
});
document.addEventListener("copy", event => {
    if (!ownCopy)
        return;
    event.clipboardData.setData("text/plain", "own");
    event.clipboardData.setData("text/html", "<b data-x=1 onclick=done()>own</b><script>done()<\/script>");
    event.clipboardData.setData("application/x-own", "{}");
    event.preventDefault();
});
addEventListener("load", () => document.title = "ready");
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
    html: RefCell<Option<String>>,
    questions: Cell<usize>,
}

impl ClipboardDelegate for Clipboard {
    fn get_text(&self, _: WebView, request: StringRequest) {
        request.success(self.text.borrow().clone());
    }

    fn get_html(&self, _: WebView, request: StringRequest) {
        if let Some(html) = self.html.borrow().clone() {
            request.success(html);
        }
    }

    fn set_text(&self, _: WebView, text: String) {
        *self.html.borrow_mut() = None;
        *self.text.borrow_mut() = text;
    }

    fn set_contents(&self, _: WebView, request: ClipboardWriteRequest) {
        *self.html.borrow_mut() = request.html().map(str::to_owned);
        *self.text.borrow_mut() = request.text().unwrap_or_default().to_owned();
        request.done();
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
        self.press_with(key, Modifiers::empty());
    }

    fn press_with(&self, key: &str, others: Modifiers) {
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
                    command | others,
                    false,
                    false,
                ),
            ));
        }
    }

    /// Pastes `html` into the editable element with `before`, where `[` and `]` are the ends of the
    /// selection. Returns what is there then, with `|` for the caret.
    fn paste_into(&self, before: &str, html: &str, others: Modifiers) -> String {
        match self.only_paste_into(before, html, others) {
            true => self.evaluate("shown()"),
            false => "nothing".into(),
        }
    }

    fn only_paste_into(&self, before: &str, html: &str, others: Modifiers) -> bool {
        self.evaluate(&format!("prepare({before:?})"));
        *self.clipboard.html.borrow_mut() = Some(html.to_owned());
        *self.clipboard.text.borrow_mut() = "plain".into();
        self.wait_for_rest();
        self.press_with("v", others);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.evaluate("inputs") == "0" {
            if Instant::now() > deadline {
                return false;
            }
        }
        true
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

/// Also prints it at once, because a later part may not end.
fn note(wrong: &mut Vec<String>, what: String) {
    eprintln!("{what}");
    wrong.push(what);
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

    // Text with formats. The page gets it as it is, but what the browser inserts itself is clean.
    page.is_ready.set(false);
    browser.webview.load(Url::parse(RICH_PAGE).unwrap());
    browser.wait_until(&|| page.is_ready.get());
    let none = Modifiers::empty();
    let mut wrong = vec![];
    // Nobody may ask this server for anything.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let port = server.local_addr().unwrap().port().to_string();
    for (before, html, after) in [
        // Within a line.
        ("a[]b", "<meta charset=utf-8><b>new</b>", "a<b>new|</b>b"),
        ("a[x]b", "<a href=\"https://b.com/c?d=1\">new</a>", "a<a href=\"https://b.com/c?d=1\">new</a>|b"),
        ("<p>a[]b</p>", "<p>new</p>", "<p>anew|b</p>"),
        // Paragraphs: the first and the last join the text around them.
        (
            "<p>a[]b</p>",
            "<p>1</p>\n<p><i>2</i></p>\n<p>3</p>",
            "<p>a1</p><p><i>2</i></p><p>3|b</p>",
        ),
        ("<p><br>[]</p>", "<h2>1</h2><p>2</p>", "<h2>1</h2><p>2|</p>"),
        ("<p>a[]</p>", "<ul><li>1</li><li>2</li></ul>", "<p>a</p><ul><li>1</li><li>2|</li></ul>"),
        (
            "<ul><li>a[]</li><li>b</li></ul>",
            "<ol><li>1</li><li>2</li></ol>",
            "<ul><li>a</li><li>1</li><li>2|</li><li>b</li></ul>",
        ),
        ("[]", "<p>1</p><table><tr><td>2</td></tr></table>", "<p>1</p><table><tbody><tr><td>2|</td></tr></tbody></table>"),
        // Scripts, handlers, other addresses, and what looks for its own in the page.
        (
            "a[]",
            "<img src=x onerror=done()><script>done()</script><script src=\"http://127.0.0.1:PORT/s\"></script><link rel=stylesheet href=\"http://127.0.0.1:PORT/l\"><link rel=preload as=image href=\"http://127.0.0.1:PORT/preload\"><link rel=prefetch href=\"http://127.0.0.1:PORT/prefetch\"><link rel=modulepreload href=\"http://127.0.0.1:PORT/module\"><link rel=icon href=\"http://127.0.0.1:PORT/icon\"><link rel=preconnect href=\"http://127.0.0.1:PORT/\"><meta http-equiv=refresh content=\"0;url=http://127.0.0.1:PORT/refresh\"><a href=\"javascript:done()\" onclick=done() id=i class=c data-x=1 target=t ping=\"https://b.com\">new</a><iframe src=\"http://127.0.0.1:PORT/f\"></iframe><svg onload=done()></svg><math><mtext></mtext></math><x-y>z</x-y>",
            "a<img><a>new</a>z|",
        ),
        ("a[]", "<style>*{color:red}</style><form action=\"https://b.com\"><input name=n>in</form><object data=\"http://127.0.0.1:PORT/o\"></object><embed src=\"http://127.0.0.1:PORT/e\"><video src=\"http://127.0.0.1:PORT/v\" poster=\"http://127.0.0.1:PORT/w\"></video><picture><source srcset=\"http://127.0.0.1:PORT/c\"></picture><input type=image src=\"http://127.0.0.1:PORT/i\"><svg><image href=\"http://127.0.0.1:PORT/g\" /></svg><style>@import \"http://127.0.0.1:PORT/y\";</style>", "ain|"),
        (
            "a[]",
            "<span style=\"position:fixed; top:0; color:red; background:url(http://127.0.0.1:PORT/p); background-image:url(//b.com/p); background-color:rgb(1, 2, 3)\">new</span>",
            "a<span style=\"color: red; background-color: rgb(1, 2, 3);\">new|</span>",
        ),
        ("a[]", "<span style=\"color:var(--x); width:expression(done()); color:\\75rl(x); text-indent:-99px; line-height:calc(1px); vertical-align: -.5em\">new</span>", "anew|"),
        // Pictures that only tell that they were loaded, and text that nobody saw.
        (
            "a[]",
            "new<img src=\"http://127.0.0.1:PORT/t\" width=1 height=1><img src=\"http://127.0.0.1:PORT/t\" style=\"display:none\"><div style=\"display:none\">hidden</div><span hidden>hidden</span>",
            "anew|",
        ),
        // As Chromium writes it. What the text around it looks like anyway is left out.
        (
            "a[]",
            "<meta charset='utf-8'><span style=\"color: rgb(0, 0, 0); font-style: normal; font-weight: 400; letter-spacing: normal; orphans: 2; text-align: start; white-space: normal; text-decoration-color: initial; display: inline !important; float: none;\">new <b>b</b></span>",
            "anew <b>b|</b>",
        ),
        // As Google Docs writes it.
        (
            "a[]",
            "<b style=\"font-weight:normal;\" id=\"docs-internal-guid-1\"><span style=\"font-weight:700\">new</span></b>",
            "a<span style=\"font-weight: 700;\">new|</span>",
        ),
    ] {
        let html = html.replace("PORT", &port);
        let now = browser.paste_into(before, &html, none);
        if now != after {
            note(&mut wrong, format!("{html}\n  is {now}\n  not {after}"));
        }
        assert_eq!(browser.evaluate("hasRun"), "false");
    }
    browser.wait_for_rest();
    while let Ok((mut connection, _)) = server.accept() {
        connection.set_nonblocking(false).unwrap();
        let _ = connection.set_read_timeout(Some(Duration::from_secs(1)));
        let mut request = [0; 50];
        let length = connection.read(&mut request).unwrap_or_default();
        note(&mut wrong, format!("loaded {}", String::from_utf8_lossy(&request[..length])));
    }
    // The events tell about it, and one step undoes it.
    browser.only_paste_into("<p>a[]b</p>", "<p onclick=done()>1</p><p>2</p>", none);
    assert_eq!(browser.evaluate("raw"), "<p onclick=done()>1</p><p>2</p>");
    assert_eq!(browser.evaluate("told"), "insertFromPaste plain <p>1</p><p>2</p>");
    browser.press("z");
    browser.wait_until(&|| browser.evaluate("box.innerHTML") == "<p>ab</p>");
    // Only the text, if the user wants that, or the element takes nothing else.
    let text = browser.paste_into("a[]b", "<b>new</b>", Modifiers::SHIFT);
    assert_eq!(text, "aplain|b");
    assert_eq!(browser.evaluate("raw"), "");
    browser.evaluate("box.contentEditable = 'plaintext-only'");
    assert_eq!(browser.paste_into("a[]b", "<b>new</b>", none), "aplain|b");
    browser.evaluate("box.contentEditable = 'true'");

    // Copying keeps the formats, and what looks like the text around it is not told.
    for (selected, html, text) in [
        ("a[b]c", None, "b"),
        ("<p>a<b>b[c]</b>d</p>", Some("<b>c</b>"), "c"),
        ("<p>[a<b>b</b>c]</p>", Some("a<b>b</b>c"), "abc"),
        (
            "<ul><li>[a</li><li onclick=done()><a href=/c>b</a>]</li></ul>",
            Some("<ul><li>a</li><li><a>b</a></li></ul>"),
            "a\nb",
        ),
        (
            "<p>[a<input value=secret><textarea>secret</textarea><x-y value=secret><b>b</b></x-y>]</p>",
            Some("a<b>b</b>"),
            "ab",
        ),
        ("<h2>[a]</h2>", Some("<h2>a</h2>"), "a"),
        (
            "<p>[a</p><p style=\"color:red\">b]c</p>",
            Some("<p>a</p><p style=\"color: rgb(255, 0, 0);\">b</p>"),
            "a\n\nb",
        ),
    ] {
        browser.evaluate(&format!("prepare({selected:?})"));
        clipboard.text.borrow_mut().clear();
        browser.press("c");
        browser.wait_until(&|| !clipboard.text.borrow().is_empty());
        let now = (clipboard.html.borrow().clone(), clipboard.text.borrow().clone());
        if (now.0.as_deref(), &*now.1) != (html, text) {
            note(&mut wrong, format!("{selected}\n  is {now:?}\n  not {html:?} {text:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // What a page itself puts there is clean for other programs.
    browser.evaluate("ownCopy = true");
    clipboard.text.borrow_mut().clear();
    browser.press("c");
    browser.wait_until(&|| !clipboard.text.borrow().is_empty());
    assert_eq!(*clipboard.text.borrow(), "own");
    assert_eq!(clipboard.html.borrow().as_deref(), Some("<b data-x=\"1\">own</b>"));
}
