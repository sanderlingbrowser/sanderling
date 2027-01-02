//! What keys alone do on pages, as in Chromium: where Tab goes, what clicks, what scrolls, and what
//! they change in lists, sliders and text. One test, because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Code, DeviceIntRect, DeviceIntSize, EmbedderControl, InputEvent, InputEventId,
    InputEventResult, JSValue, Key, KeyState, KeyboardEvent, LoadStatus, Location, Modifiers,
    NamedKey, Opts, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(90);

/// Something that makes the page long.
const LONG: &str = "<div style='height: 3000px'></div>";

/// What has the focus, also in frames and shadow trees, and then what else the page answers.
const STATE: &str = "(() => {
  let focused = document.activeElement;
  let root;
  while ((root = focused.contentDocument || focused.shadowRoot) && root.activeElement) {
    focused = root.activeElement;
  }
  return [focused.id || focused.tagName, ...[EXTRA].flat()].join(' ');
})()";

const LIST: &str = "<select id=a oninput='n++' onchange='n++'><option>Apple<option>Banana
     <option disabled>Blackberry<option>Blueberry<option>Cherry<option>Elder</select>
     <select id=b multiple><option>1<option>2<option>3</select><script>var n = 0</script>";

/// What is chosen in the first list, how many events that made, and what is chosen in the second.
const LIST_STATE: &str =
    "[a.value, n, [...b.selectedOptions].map((option) => option.value).join('+')]";

struct Case {
    name: &'static str,
    page: String,
    /// More to look at than the focus.
    extra: &'static str,
    /// Keys, and what the page says afterwards.
    steps: &'static [(&'static str, &'static str)],
}

fn case(
    name: &'static str,
    page: impl Into<String>,
    extra: &'static str,
    steps: &'static [(&'static str, &'static str)],
) -> Case {
    let page = page.into();
    Case {
        name,
        page,
        extra,
        steps,
    }
}

fn cases() -> Vec<Case> {
    vec![
        case(
            "order",
            "<button id=a>a</button><button id=b tabindex=1>b</button><button tabindex=-1>c</button>
             <button disabled>d</button><div inert><button>e</button></div><input id=f>",
            "",
            &[
                ("Tab Tab", "a"),
                ("Tab", "f"),
                // The end of the page. The next one starts again.
                ("Tab", "BODY"),
                ("Tab", "b"),
                ("Shift+Tab", "BODY"),
                ("Shift+Tab", "f"),
            ],
        ),
        case(
            "frame",
            "<button id=a>a</button><iframe srcdoc='<button id=b>b</button>'></iframe><button id=c>c",
            "",
            &[("Tab Tab", "b"), ("Tab", "c"), ("Tab", "BODY"), ("Shift+Tab Shift+Tab", "b")],
        ),
        case(
            "scroll areas",
            format!(
                "<div id=a style='overflow: auto; height: 50px'>{LONG}</div>
                 <div style='overflow: auto; height: 50px'>{LONG}<button id=b>b</button></div>"
            ),
            "a.scrollTop",
            &[("Tab", "a 0"), ("ArrowDown", "a 40"), ("Tab", "b 40"), ("Tab", "BODY 40")],
        ),
        // It comes after its button, wherever it is.
        case(
            "popover",
            "<button id=a popovertarget=p>a</button><button id=b>b</button>
             <div id=p popover><button id=c>c</button></div>",
            "p.matches(':popover-open')",
            &[
                ("Tab Enter", "a true"),
                ("Tab", "c true"),
                ("Tab", "b true"),
                ("Shift+Tab", "c true"),
                ("Shift+Tab", "a true"),
                ("Tab Escape", "a false"),
            ],
        ),
        case(
            "dialog",
            "<button id=a onclick=d.showModal()>a</button><dialog id=d><form method=dialog>
             <input id=b><button id=c value=yes>c</button></form></dialog>",
            "[d.open, d.returnValue]",
            &[
                ("Tab Space", "b true "),
                ("Tab", "c true "),
                ("Tab", "BODY true "),
                ("Tab", "b true "),
                ("Escape", "a false "),
                // The form closes it.
                ("Enter Enter", "a false yes"),
            ],
        ),
        case(
            "image map and SVG links",
            "<img usemap='#m' width=50 height=50
              src='data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\"/>'>
             <map name=m><area id=a href='#a' shape=rect coords='0,0,9,9'><area></map>
             <svg width=50 height=50><a id=b href='#b'><rect width=50 height=50 /></a></svg>",
            "location.hash",
            &[("Tab", "a "), ("Enter", "a #a"), ("Tab", "b #a"), ("Enter", "b #b")],
        ),
        // Tab goes on from where the focus was.
        case(
            "removed",
            "<button id=a>a</button><button id=b onclick=this.remove()>b</button><button id=c>c</button>
             <button id=d onclick='disabled = true'>d</button><button id=e>e</button>",
            "",
            &[
                ("Tab Tab Enter", "BODY"),
                ("Tab", "c"),
                ("Tab Enter", "BODY"),
                ("Tab", "e"),
            ],
        ),
        case(
            "removed, backwards",
            "<button id=a>a</button><p><button id=b onclick=parentNode.remove()>b</button></p>
             <button id=c>c</button>",
            "",
            &[("Tab Tab Enter Shift+Tab", "a")],
        ),
        case(
            "fragment",
            format!("<a href='#t'>a</a><button>b</button>{LONG}<p id=t>t</p><button id=c>c</button>"),
            "",
            &[("Tab Enter Tab", "c")],
        ),
        // Space clicks when it is let go, and only on what is like a button.
        case(
            "clicks",
            format!(
                "<a id=a href='javascript:0' onclick='n++'>a</a><button id=b onclick='n++'>b</button>
                 <input id=c type=checkbox onclick='n++'><div id=d tabindex=0 onclick='n++'>d</div>
                 <button id=e onkeyup='event.preventDefault()' onclick='n++'>e</button>{LONG}
                 <script>var n = 0</script>"
            ),
            "[n, c.checked, scrollY > 0]",
            &[
                ("Tab Enter", "a 1 false false"),
                ("Space", "a 1 false true"),
                ("Home Tab Enter Space", "b 3 false false"),
                ("Tab Enter", "c 3 false false"),
                ("Space", "c 4 true false"),
                ("Tab Enter", "d 4 true false"),
                ("Tab Space", "e 4 true false"),
            ],
        ),
        case(
            "radio buttons",
            "<script>var heard = ''; for (const name of ['click', 'input', 'change'])
               addEventListener(name, (event) => heard += event.target.id + name[0] + ',')</script>
             <input type=radio name=r id=a><input type=radio name=r id=b disabled>
             <input type=radio name=r id=c><input type=radio name=r id=d><button id=e>e</button>",
            "[heard, document.querySelector(':checked')?.id]",
            &[
                ("Tab", "a  "),
                ("ArrowDown", "c cc,ci,cc, c"),
                ("ArrowRight ArrowRight ArrowUp", "d cc,ci,cc,dc,di,dc,ac,ai,ac,dc,di,dc, d"),
                ("Tab", "e cc,ci,cc,dc,di,dc,ac,ai,ac,dc,di,dc, d"),
                ("Shift+Tab", "d cc,ci,cc,dc,di,dc,ac,ai,ac,dc,di,dc, d"),
            ],
        ),
        case(
            "slider",
            "<input id=a type=range oninput='n++' onchange='n++'>
             <input id=b type=range min=0 max=1 step=0.1 value=0.5><script>var n = 0</script>",
            "[a.value, n, b.value]",
            &[
                ("Tab ArrowRight", "a 51 2 0.5"),
                ("ArrowDown PageUp", "a 60 6 0.5"),
                ("End", "a 100 8 0.5"),
                ("ArrowUp", "a 100 8 0.5"),
                ("Home", "a 0 10 0.5"),
                ("Tab ArrowUp", "b 0 10 0.6"),
            ],
        ),
        case(
            "numbers",
            "<input id=a type=number step=0.1 value=0.2><input id=b type=number readonly value=5>
             <input id=c type=number min=2 max=3><input id=d type=date value=2026-12-31>",
            "[a.value, b.value, c.value, d.value]",
            &[
                ("Tab ArrowUp ArrowUp", "a 0.4 5  2026-12-31"),
                ("ArrowDown", "a 0.3 5  2026-12-31"),
                ("Tab ArrowUp", "b 0.3 5  2026-12-31"),
                ("Tab ArrowUp", "c 0.3 5 2 2026-12-31"),
                ("ArrowUp ArrowUp", "c 0.3 5 3 2026-12-31"),
                ("Tab ArrowUp", "d 0.3 5 3 2027-01-01"),
            ],
        ),
        case(
            "list",
            LIST,
            LIST_STATE,
            &[
                ("Tab End", "a Elder 2 "),
                ("End", "a Elder 2 "),
                ("Home PageDown", "a Cherry 6 "),
                ("b", "a Banana 8 "),
                ("b", "a Blueberry 10 "),
                ("Tab ArrowDown", "b Blueberry 10 1"),
                ("Shift+ArrowDown", "b Blueberry 10 1+2"),
                ("ArrowDown", "b Blueberry 10 3"),
            ],
        ),
        // On a Mac, arrows open the menu of a list and choose nothing yet, as in other browsers.
        case(
            "arrows in a list",
            LIST,
            LIST_STATE,
            if cfg!(target_os = "macos") {
                &[("Tab ArrowDown", "a Apple 0 ")]
            } else {
                &[
                    ("Tab ArrowDown ArrowDown", "a Blueberry 4 "),
                    ("ArrowUp", "a Banana 6 "),
                    ("Alt+ArrowDown", "a Banana 6 "),
                ]
            },
        ),
        case(
            "forms",
            "<form><input id=a><input id=b type=checkbox><button id=c value=1>c</button></form>
             <form><input id=d></form><form><input id=e><input></form><script>var heard = '';
             onsubmit = (event) => { heard += event.submitter?.id ?? '-'; return false; }</script>",
            "heard",
            &[
                ("Tab Enter", "a c"),
                ("Tab Enter", "b cc"),
                ("Tab Enter", "c ccc"),
                ("Tab Enter", "d ccc-"),
                ("Tab Enter", "e ccc-"),
            ],
        ),
        case(
            "access keys",
            "<button id=a accesskey=k onclick='n++'>a</button><script>var n = 0</script>",
            "n",
            if cfg!(target_os = "macos") {
                &[("Control+Alt+k", "a 1")]
            } else {
                &[("Alt+k", "a 1"), ("Shift+Alt+k", "a 2")]
            },
        ),
        case(
            "page",
            LONG,
            "scrollY",
            &[
                ("ArrowDown", "BODY 40"),
                ("Space", "BODY 565"),
                ("Shift+Space ArrowUp", "BODY 0"),
                ("PageDown", "BODY 525"),
                ("End Home", "BODY 0"),
                ("Control+End", "BODY 2416"),
            ],
        ),
        // Nothing with the focus is beneath the bars at the top and the bottom.
        case(
            "bars",
            format!(
                "<style>html {{ scroll-padding: 100px 0 80px }} p {{ height: 140px }}</style>{}",
                "<p><a href='#'>link</a></p>".repeat(12)
            ),
            "(({ top, bottom }) => top >= 100 && bottom <= 520 || top)
               (document.activeElement.getBoundingClientRect())",
            &[
                ("Tab Tab", "A true"),
                ("Tab", "A true"),
                ("Tab", "A true"),
                ("Tab", "A true"),
                ("Tab Tab Tab", "A true"),
                ("Shift+Tab Shift+Tab", "A true"),
                ("Shift+Tab", "A true"),
            ],
        ),
        case(
            "text field",
            "<input id=a value='one two three'>",
            "[a.selectionStart, a.selectionEnd]",
            &[
                ("Tab", "a 0 13"),
                ("ArrowLeft", "a 0 0"),
                ("Shift+ArrowRight", "a 0 1"),
                ("End", "a 13 13"),
            ],
        ),
        // The page hears once of each change, at Enter or when the focus leaves, and of nothing else.
        case(
            "what fields tell",
            "<input id=a value=ab maxlength=3><textarea id=b></textarea><input id=c><button id=d>d
             </button><script>var heard = ''; for (const name of ['input', 'change', 'select'])
               addEventListener(name, (event) => heard += event.target.id + name[0] + ',')</script>",
            "[heard]",
            &[
                ("Tab End x", "a as,ai,"),
                ("x", "a as,ai,"),
                ("Shift+ArrowLeft", "a as,ai,as,"),
                ("Tab", "b as,ai,as,ac,"),
                ("Shift+Tab Tab", "b as,ai,as,ac,as,"),
                ("y Backspace y", "b as,ai,as,ac,as,bi,bi,bi,"),
                ("Tab", "c as,ai,as,ac,as,bi,bi,bi,bc,"),
                ("z Enter", "c as,ai,as,ac,as,bi,bi,bi,bc,ci,cc,"),
                ("Tab", "d as,ai,as,ac,as,bi,bi,bi,bc,ci,cc,"),
            ],
        ),
        // Up and Down go through the lines as they are shown.
        case(
            "text area",
            "<textarea id=a rows=9 style='width: 200px; font: 16px monospace'>one two three four five
six seven eight nine ten eleven</textarea>",
            "[a.value.slice(a.selectionStart).split(' ')[0], a.selectionEnd - a.selectionStart]",
            &[
                ("Tab", "a one 0"),
                ("ArrowDown", "a five\nsix 0"),
                ("ArrowDown", "a six 0"),
                ("Shift+End", "a six 20"),
            ],
        ),
        case(
            "the ends of a text",
            "<textarea id=a>one two\nthree four</textarea>",
            "[a.selectionStart, a.selectionEnd]",
            if cfg!(target_os = "macos") {
                &[
                    ("Tab Meta+ArrowDown", "a 18 18"),
                    ("Control+a", "a 8 8"),
                    ("Control+e", "a 18 18"),
                    ("Meta+ArrowUp", "a 0 0"),
                ]
            } else {
                &[
                    ("Tab Control+End", "a 18 18"),
                    ("Home", "a 8 8"),
                    ("End", "a 18 18"),
                    ("Control+Home", "a 0 0"),
                ]
            },
        ),
        case(
            "editable element",
            "<div id=a contenteditable>one two</div>",
            "[getSelection().focusOffset, a.textContent]",
            &[("Tab ArrowRight", "a 1 one two"), ("x", "a 2 oxne two")],
        ),
        // On a Mac, Option is part of how the keyboard makes characters: on a Latin American or
        // Spanish one, @ is Option+Q. Elsewhere Alt is not for typing.
        case(
            "option",
            "<input id=a>",
            "a.value",
            if cfg!(target_os = "macos") {
                &[("Tab", "a "), ("Alt+@", "a @"), ("Shift+Alt+@", "a @@")]
            } else {
                &[("Tab", "a "), ("Alt+@", "a "), ("Shift+Alt+@", "a ")]
            },
        ),
        case(
            "context menu",
            "<button id=a>a</button><script>var heard = [];
             oncontextmenu = (event) => {
               heard = [event.target.id, event.button, event.isTrusted, event.clientX > 0];
             }</script>",
            "heard",
            &[("Tab ContextMenu", "a a -1 true true")],
        ),
    ]
}

/// The ring around the focused button can be seen on light and dark pages.
const RING: &str =
    "<style>body { margin: 0; background: COLOR } button { margin: 20px; width: 60px;
  height: 40px; border: 0; background: COLOR }</style><button>a</button>";

struct Page {
    context: Rc<SoftwareRenderingContext>,
    /// The colours in the window.
    picture: RefCell<Vec<[u8; 4]>>,
    is_loaded: Cell<bool>,
    handled: Cell<usize>,
    menus: Cell<usize>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        let window = DeviceIntRect::from_size(DeviceIntSize::new(800, 600));
        let picture = self.context.read_to_image(window).unwrap();
        self.picture
            .replace(picture.pixels().map(|pixel| pixel.0).collect());
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_input_event_handled(&self, _: WebView, _: InputEventId, _: InputEventResult) {
        self.handled.set(self.handled.get() + 1);
    }

    fn show_embedder_control(&self, _: WebView, control: EmbedderControl) {
        if matches!(
            control,
            EmbedderControl::ContextMenu(_) | EmbedderControl::SelectElement(_)
        ) {
            self.menus.set(self.menus.get() + 1);
        }
    }
}

struct Browser {
    servo: Servo,
    context: Rc<SoftwareRenderingContext>,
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

    fn open(&self, html: &str) -> (WebView, Rc<Page>) {
        let mut url = Url::parse("data:text/html,").unwrap();
        let html = format!("<!DOCTYPE html><meta charset=utf-8><body>{html}");
        url.set_path(&format!("text/html,{}", escaped(&html)));
        let page = Rc::new(Page {
            context: self.context.clone(),
            picture: RefCell::default(),
            is_loaded: Cell::default(),
            handled: Cell::default(),
            menus: Cell::default(),
        });
        let webview = WebViewBuilder::new(&self.servo, self.context.clone())
            .delegate(page.clone())
            .url(url)
            .build();
        webview.show();
        self.wait_until("loading", || page.is_loaded.get());
        (webview, page)
    }

    fn text(&self, webview: &WebView, script: &str) -> String {
        let answer = Rc::new(RefCell::new(None));
        let slot = answer.clone();
        webview.evaluate_javascript(format!("String({script})"), move |result| {
            *slot.borrow_mut() = Some(result);
        });
        self.wait_until(script, || answer.borrow().is_some());
        match answer.take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn press(&self, webview: &WebView, page: &Page, keys: &str) {
        let mut parts: Vec<_> = keys.split('+').collect();
        let name = parts.pop().unwrap();
        let modifiers = parts.into_iter().map(|part| match part {
            "Alt" => Modifiers::ALT,
            "Control" => Modifiers::CONTROL,
            "Meta" => Modifiers::META,
            _ => Modifiers::SHIFT,
        });
        let modifiers = modifiers.collect();
        let (key, code) = match name {
            "Space" => (Key::Character(" ".into()), Code::Space),
            letter if letter.len() == 1 => (
                Key::Character(letter.into()),
                // A character that has no key of its own in the standard, such as @.
                format!("Key{}", letter.to_uppercase())
                    .parse()
                    .unwrap_or(Code::Unidentified),
            ),
            name => (
                Key::Named(name.parse::<NamedKey>().unwrap()),
                name.parse().unwrap(),
            ),
        };
        for state in [KeyState::Down, KeyState::Up] {
            let before = page.handled.get();
            webview.notify_input_event(InputEvent::Keyboard(KeyboardEvent::new_without_event(
                state,
                key.clone(),
                code,
                Location::Standard,
                modifiers,
                false,
                false,
            )));
            self.wait_until(keys, || page.handled.get() > before);
        }
    }
}

/// So that it can be a part of an address.
fn escaped(html: &str) -> String {
    let mut text = String::new();
    for letter in html.chars() {
        match letter {
            '%' | '#' | '?' | '\n' | '+' => text += &format!("%{:02X}", letter as u32),
            letter => text.push(letter),
        }
    }
    text
}

#[test]
fn keys_alone_are_enough() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    // Page processes with `SANDERLING_PROCESSES`, and the browser as `SANDERLING_CONTENT_PROGRAM`.
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: std::env::var_os("SANDERLING_PROCESSES").is_some(),
            ..Opts::default()
        })
        .preferences(sanderling::engine::preferences(false))
        .build();
    let browser = Browser { servo, context };

    let mut wrong = Vec::new();
    for Case {
        name,
        page,
        extra,
        steps,
    } in cases()
    {
        let (webview, events) = browser.open(&page);
        let state = STATE.replace("EXTRA", extra);
        for (keys, expected) in steps {
            for key in keys.split(' ') {
                browser.press(&webview, &events, key);
            }
            // The focus goes in and out of frames, and pages scroll, a bit later.
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let answer = browser.text(&webview, &state);
                if answer == *expected {
                    break;
                }
                if Instant::now() > deadline {
                    wrong.push(format!("{name}, {keys}: {answer:?} and not {expected:?}"));
                    break;
                }
            }
        }
        if ["context menu", "arrows in a list"].contains(&name) {
            browser.wait_until("the menu", || events.menus.get() == 1);
        }
    }

    for (color, line) in [
        ("white", [16, 16, 16, 255]),
        ("black", [255, 255, 255, 255]),
    ] {
        let (webview, events) = browser.open(&RING.replace("COLOR", color));
        browser.press(&webview, &events, "Tab");
        let deadline = Instant::now() + Duration::from_secs(5);
        let count = || {
            events
                .picture
                .borrow()
                .iter()
                .filter(|found| **found == line)
                .count()
        };
        while count() < 100 {
            if Instant::now() > deadline {
                wrong.push(format!("no ring on {color}: {}", count()));
                break;
            }
            browser.servo.spin_event_loop();
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
