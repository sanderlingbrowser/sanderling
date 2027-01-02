//! Checks the debugger with real pages in processes of their own: a script stands still at a
//! breakpoint, tells what it knows, takes steps and goes on, and nothing that happens to its tab
//! leaves it standing. All in one test, because a process can have only one Servo.

#[allow(dead_code)]
#[path = "../src/inspect/mod.rs"]
mod inspect;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use inspect::{Answer, Client, Event, Inspector};
use serde_json::{Value, json};
use servo::{
    Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    UserContentManager, WebView, WebViewBuilder, WebViewId, debugging,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);

const PAGE: &str = "<!DOCTYPE html><title>loading</title>
<script src=/a.js></script>
<script>
document.title = 'ready';
</script>";

const SCRIPT: &str = "function add(a, b) {
    const sum = a + b;
    return twice(sum);
}
function twice(n) {
    return n * 2;
}
function start() {
    document.title = `is ${add(2, 3)}`;
}
";

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
    let (kind, body) = match first.split(' ').nth(1) {
        Some("/") => ("text/html", PAGE),
        Some("/a.js") => ("text/javascript", SCRIPT),
        Some("/other") => ("text/html", "<!DOCTYPE html><title>other</title>"),
        _ => ("text/plain", ""),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

struct Browser {
    servo: Servo,
    inspector: Inspector,
    events: RefCell<VecDeque<Event>>,
    client: RefCell<Option<Client>>,
}

impl Browser {
    #[track_caller]
    fn wait<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.servo.spin_event_loop();
            self.inspector.hear_debugger();
            if let Some(client) = &*self.client.borrow() {
                self.events.borrow_mut().append(&mut client.take_events());
            }
            if let Some(result) = done() {
                return result;
            }
            assert!(Instant::now() < deadline, "timed out: {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[track_caller]
    fn ask(&self, tab: WebViewId, method: &str, params: Value) -> Answer {
        let answer = Rc::new(RefCell::new(None));
        let answered = answer.clone();
        self.inspector.call(tab, method, params, move |it| {
            answered.replace(Some(it));
        });
        self.wait(method, || answer.take())
    }

    #[track_caller]
    fn get(&self, tab: WebViewId, method: &str, params: Value) -> Value {
        self.ask(tab, method, params).unwrap_or_else(|error| panic!("{method}: {}", error.message))
    }

    /// Forgets the events before it as well.
    #[track_caller]
    fn event(&self, method: &str, is_meant: impl Fn(&Value) -> bool) -> Value {
        self.wait(method, || {
            let mut events = self.events.borrow_mut();
            let at = events.iter().position(|it| it.method == method && is_meant(&it.params))?;
            events.drain(..=at).next_back().map(|event| event.params)
        })
    }

    #[track_caller]
    fn paused(&self) -> Value {
        self.event("Debugger.paused", |_| true)
    }

    #[track_caller]
    fn title(&self, view: &WebView, wanted: &str) {
        self.wait(wanted, || (view.page_title().as_deref() == Some(wanted)).then_some(()));
    }

    /// Loads the page again, also when its title was the same before.
    #[track_caller]
    fn load_again(&self, view: &WebView) {
        run(view, "document.title = 'old'");
        self.title(view, "old");
        view.reload();
        self.title(view, "ready");
    }
}

/// Does not wait, as the script may stand still.
fn run(view: &WebView, script: &str) {
    view.evaluate_javascript(script, |_| {});
}

/// The function and the line of the innermost call, from 0.
fn place(pause: &Value) -> (&str, u64) {
    let frame = &pause["callFrames"][0];
    let line = frame["location"]["lineNumber"].as_u64().unwrap();
    (frame["functionName"].as_str().unwrap(), line)
}

#[cfg(target_os = "linux")]
fn page_processes() -> usize {
    use std::fs;
    let is_for_pages = |process: &str| {
        let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
        String::from_utf8_lossy(&arguments).contains("--content-process")
    };
    fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .map(|children| children.split_whitespace().filter(|it| is_for_pages(it)).count())
        .sum()
}

#[test]
fn scripts_stand_still_and_go_on() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var("SANDERLING_CONTENT_PROGRAM", env!("CARGO_BIN_EXE_sanderling"));
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(answer));
        }
    });
    let address = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let script = address.join("a.js").unwrap();
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(200, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts { hard_fail: false, multiprocess: true, ..Opts::default() })
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let inspector = Inspector::new(Rc::new(UserContentManager::new(&servo)));
    let open = || WebViewBuilder::new(&servo, context.clone()).url(address.clone()).build();
    let (view, other) = (open(), open());
    let (events, client) = Default::default();
    let browser = Browser { servo, inspector, events, client };
    browser.title(&view, "ready");
    browser.title(&other, "ready");
    let tab = view.id();
    let nothing = || json!({});

    // Nothing stands still before somebody asks for it.
    assert!(!debugging::is_debugged(tab));
    assert!(browser.ask(tab, "Debugger.pause", nothing()).is_err());
    browser.client.replace(Some(browser.inspector.watch(&view)));
    browser.get(tab, "Debugger.enable", nothing());
    let breakpoint = json!({ "url": script.as_str(), "lineNumber": 1 });
    let set = browser.get(tab, "Debugger.setBreakpointByUrl", breakpoint.clone());
    assert!(browser.ask(tab, "Debugger.setBreakpointByUrl", breakpoint).is_err());
    browser.load_again(&view);
    let parsed = browser.event("Debugger.scriptParsed", |it| it["url"] == script.as_str());
    let source = json!({ "scriptId": parsed["scriptId"] });
    let source = browser.get(tab, "Debugger.getScriptSource", source);
    assert_eq!(source["scriptSource"], SCRIPT);

    // What a script knows that stands still.
    run(&view, "start()");
    let pause = browser.paused();
    assert_eq!(place(&pause), ("add", 1));
    assert_eq!(pause["hitBreakpoints"], json!([set["breakpointId"]]));
    assert_eq!(pause["callFrames"][1]["functionName"], "start");
    let scope = &pause["callFrames"][0]["scopeChain"][0];
    assert_eq!(scope["type"], "local");
    let object = json!({ "objectId": scope["object"]["objectId"] });
    let locals = browser.get(tab, "Runtime.getProperties", object.clone());
    let value = |name: &str| {
        let mut all = locals["result"].as_array().unwrap().iter();
        all.find(|it| it["name"] == name).unwrap_or_else(|| panic!("{locals}"))["value"].clone()
    };
    assert_eq!((&value("a")["value"], &value("b")["value"]), (&json!(2), &json!(3)));
    let evaluate = |text: &str| {
        let frame = &pause["callFrames"][0]["callFrameId"];
        let params = json!({ "callFrameId": frame, "expression": text });
        browser.ask(tab, "Debugger.evaluateOnCallFrame", params)
    };
    assert_eq!(evaluate("a * 10 + b").unwrap()["result"]["value"], 23);
    assert_eq!(evaluate("this").unwrap()["result"]["className"], "Window");
    assert!(evaluate("missing()").unwrap()["exceptionDetails"].is_object());

    // Another tab with the same page goes on, and has no debugger.
    run(&other, "start()");
    browser.title(&other, "is 10");
    assert!(browser.ask(other.id(), "Debugger.resume", nothing()).is_err());
    assert_eq!(view.page_title().as_deref(), Some("ready"));

    // Steps.
    browser.get(tab, "Debugger.stepOver", nothing());
    assert_eq!(place(&browser.paused()), ("add", 2));
    assert!(evaluate("a").is_err(), "that pause is over");
    assert!(browser.ask(tab, "Runtime.getProperties", object).is_err());
    browser.get(tab, "Debugger.stepInto", nothing());
    assert_eq!(place(&browser.paused()), ("twice", 5));
    browser.get(tab, "Debugger.stepOut", nothing());
    assert_ne!(place(&browser.paused()).0, "twice");
    browser.get(tab, "Debugger.resume", nothing());
    browser.event("Debugger.resumed", |_| true);
    browser.title(&view, "is 10");

    // A condition is looked at right after the script goes on, and does not end with the pause.
    let breakpoint = json!({ "url": script.as_str(), "lineNumber": 5, "condition": "n >= 0" });
    let set = browser.get(tab, "Debugger.setBreakpointByUrl", breakpoint);
    run(&view, "for (let i = 0; i < 30; i++) { debugger; twice(i) } document.title = 'all'");
    for round in 0..30 {
        assert_ne!(place(&browser.paused()).0, "twice", "round {round}");
        browser.get(tab, "Debugger.resume", nothing());
        assert_eq!(place(&browser.paused()), ("twice", 5), "round {round}");
        browser.get(tab, "Debugger.resume", nothing());
    }
    browser.title(&view, "all");
    let gone = json!({ "breakpointId": set["breakpointId"] });
    browser.get(tab, "Debugger.removeBreakpoint", gone);

    // Exceptions.
    browser.get(tab, "Debugger.setPauseOnExceptions", json!({ "state": "all" }));
    // The script would take another way to the page than this. The answer shows that it is there.
    let source = json!({ "scriptId": parsed["scriptId"] });
    browser.get(tab, "Debugger.getScriptSource", source);
    run(&view, "try { throw new Error('caught') } catch { document.title = 'went on' }");
    let pause = browser.paused();
    assert_eq!(pause["reason"], "exception");
    browser.get(tab, "Debugger.setPauseOnExceptions", json!({ "state": "none" }));
    browser.get(tab, "Debugger.resume", nothing());
    browser.title(&view, "went on");

    // Another page, and the same one again.
    run(&view, "start()");
    browser.paused();
    view.load(address.join("other").unwrap());
    browser.title(&view, "other");
    // The page that was left goes on and changes its title, which is not that of the tab any more.
    let later = Instant::now() + Duration::from_millis(500);
    browser.wait("a moment", || (Instant::now() > later).then_some(()));
    assert_eq!(view.page_title().as_deref(), Some("other"));
    view.load(address.clone());
    browser.title(&view, "ready");
    run(&view, "start()");
    browser.paused();
    view.reload();
    browser.event("Debugger.scriptParsed", |it| it["url"] == script.as_str());
    browser.title(&view, "ready");

    // Nobody looks any more.
    run(&view, "start()");
    browser.paused();
    browser.client.replace(None);
    browser.title(&view, "is 10");
    assert!(!debugging::is_debugged(tab));

    // The tab is closed. Only the engine is told, not the inspector.
    browser.client.replace(Some(browser.inspector.watch(&view)));
    browser.events.borrow_mut().clear();
    browser.get(tab, "Debugger.enable", nothing());
    let breakpoint = json!({ "url": script.as_str(), "lineNumber": 1 });
    browser.get(tab, "Debugger.setBreakpointByUrl", breakpoint);
    browser.load_again(&view);
    run(&view, "start()");
    browser.paused();
    drop(view);
    browser.wait("the tab is gone", || (!debugging::is_debugged(tab)).then_some(()));
    #[cfg(target_os = "linux")]
    browser.wait("its process has ended", || (page_processes() == 1).then_some(()));
    run(&other, "document.title = 'still here'");
    browser.title(&other, "still here");
}
