//! Records a page as the developer tools do, and checks what comes back: which function took the
//! time, the task that kept the page busy, and what else a page does. All in one test, because a
//! process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use servo::{
    LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    StringRequest, UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WorldDocumentId,
    WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

#[path = "../src/inspect/mod.rs"]
#[allow(dead_code)]
mod inspect;

use inspect::performance::{Kind, Recording, Times, read};
use inspect::{Answer, Inspector};

const TIMEOUT: Duration = Duration::from_secs(30);

const PAGE: &str = r#"<!DOCTYPE html><title>page</title><p id="text">text</p>
<script src="/work.js"></script>"#;

/// The time is taken from the clock, so that the result does not depend on the computer.
const WORK: &str = "\
function rest(count) { let sum = 0; for (let i = 0; i < count; i++) sum += i % 7; return sum; }
function spin() {
  const end = performance.now() + 200;
  let sum = 0;
  while (performance.now() < end) sum += rest(50);
  return sum;
}
function busy() {
  // Machine code that calls nothing has to be stopped too.
  let sum = 0;
  for (let i = 0; i < 1e8; i++) sum = (sum + i * 3) | 0;
  return sum;
}
function start(work) {
  performance.mark('begin');
  setTimeout(() => {
    work();
    performance.measure('all of it', 'begin');
    document.getElementById('text').textContent = 'done';
    document.body.offsetWidth;
    document.title = 'done';
  }, 20);
}
";

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let Some(first) = lines.next().transpose()? else {
        return Ok(());
    };
    while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
    let (kind, body) = match first.split(' ').nth(1) {
        Some("/work.js") => ("text/javascript", WORK),
        _ => ("text/html", PAGE),
    };
    let length = body.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\n\r\n{body}"
    )
}

struct Page {
    inspector: Rc<Inspector>,
}

impl WebViewDelegate for Page {
    fn handle_world_message(&self, page: WebView, message: WorldMessage, request: StringRequest) {
        self.inspector.handle(&page, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.inspector.document_closed(document);
    }
}

struct Browser {
    servo: Servo,
    view: WebView,
    inspector: Rc<Inspector>,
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

    fn try_call(&self, method: &str, params: Value) -> Answer {
        let answer = Rc::new(RefCell::new(None));
        let place = answer.clone();
        self.inspector
            .call(self.view.id(), method, params, move |it| {
                place.replace(Some(it));
            });
        self.wait_until(method, || answer.borrow().is_some());
        answer.take().unwrap()
    }

    fn call(&self, method: &str) -> Value {
        self.try_call(method, json!({})).unwrap_or_else(|failure| panic!("{method}: {failure:?}"))
    }

    /// Has the page do something, and waits for its end.
    fn work(&self, script: &str) {
        self.view.evaluate_javascript("document.title = 'page'; 0", |_| {});
        self.wait_until("the title", || self.view.page_title().as_deref() == Some("page"));
        self.view.evaluate_javascript(format!("{script}; 0"), |_| {});
        self.wait_until(script, || self.view.page_title().as_deref() == Some("done"));
    }
}

/// Does something, and says how often a thread could sleep for a millisecond meanwhile. The profiler
/// can take no more samples than that. A busy or virtual computer may sleep for much longer.
fn naps_during(work: impl FnOnce()) -> usize {
    let is_over = Arc::new(AtomicBool::new(false));
    let seen = is_over.clone();
    let sleeper = thread::spawn(move || {
        let mut naps = 0;
        while !seen.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(1));
            naps += 1;
        }
        naps
    });
    work();
    is_over.store(true, Ordering::Relaxed);
    sleeper.join().unwrap()
}

/// The function that took the most time itself, and how much, in milliseconds.
fn top(recording: &Recording) -> (String, u64) {
    let times = Times::new(&recording.profile, 0..u32::MAX);
    let first = *times.by_own_time().first().expect("a function was seen") as usize;
    let name = recording.profile.functions[first].name().to_owned();
    (name, times.function_own[first] / 1000)
}

#[test]
fn a_recording_shows_what_took_the_time() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            thread::spawn(move || answer(stream.unwrap()));
        }
    });
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    let content = Rc::new(UserContentManager::new(&servo));
    let inspector = Rc::new(Inspector::new(content.clone()));
    let view = WebViewBuilder::new(&servo, context)
        .delegate(Rc::new(Page { inspector: inspector.clone() }))
        .user_content_manager(content)
        .url(site.clone())
        .build();
    let browser = Browser { servo, view, inspector };
    browser.wait_until("the page", || browser.view.load_status() == LoadStatus::Complete);
    let client = browser.inspector.watch(&browser.view);

    // Nothing was recorded, so there is nothing to get.
    assert!(browser.try_call("Timeline.stop", json!({})).is_err());

    // The timeline.
    browser.call("Timeline.start");
    assert!(browser.try_call("Profiler.start", json!({})).is_err());
    let naps = naps_during(|| browser.work("start(spin)"));
    let recording = read(&browser.call("Timeline.stop")).unwrap();
    let find = |kind: Kind, name: &str| {
        let found = recording.entries.iter().find(|it| it.kind == kind && recording.name(it) == name);
        found.unwrap_or_else(|| panic!("no {kind:?} with the name {name}"))
    };
    let timer = find(Kind::Timer, "timer");
    assert!(timer.length >= 200_000, "{timer:?}");
    let long = recording.long_tasks().find(|task| task.start <= timer.start && task.end() >= timer.end());
    assert!(long.is_some(), "the task of the timer is a long one");
    let measure = find(Kind::Measure, "all of it");
    assert!(measure.length >= 200_000, "{measure:?}");
    assert!(find(Kind::Mark, "begin").start <= timer.start);
    let layout = find(Kind::Layout, "layout for a script");
    assert!(layout.start >= timer.start && layout.end() <= timer.end());
    let profile = &recording.profile;
    let times = Times::new(profile, 0..u32::MAX);
    let place = |name: &str| profile.functions.iter().position(|it| it.0 == name).expect("it ran");
    let spin = place("spin");
    let spent = times.function_total[spin] / 1000;
    assert!((150..=300).contains(&spent), "{spent} ms in spin");
    assert_eq!(profile.functions[spin].1, site.join("work.js").unwrap().as_str());
    assert_eq!(profile.functions[spin].3, 2);
    // A sample about every millisecond, if the computer has the time.
    let samples = profile.samples.len();
    assert!(samples > 4 && samples * 8 > naps, "{samples} samples, {naps} naps");
    assert!(["spin", "rest"].contains(&top(&recording).0.as_str()), "{:?}", top(&recording));

    // One loop that calls nothing. The interrupts must not make it much slower, let alone stop it.
    let took = |script: &str| {
        let started = Instant::now();
        browser.work(script);
        started.elapsed()
    };
    took("start(busy)");
    let without = took("start(busy)");
    browser.call("Timeline.start");
    let with = took("start(busy)");
    let recording = read(&browser.call("Timeline.stop")).unwrap();
    assert!(with < without * 2 + Duration::from_millis(100), "{with:?} instead of {without:?}");
    let (name, own) = top(&recording);
    assert_eq!(name, "busy");
    assert!(own * 2 > with.as_millis() as u64 / 2, "{own} ms of {with:?}");

    // The profiler with Chrome's names.
    browser.call("Profiler.enable");
    browser.call("Profiler.start");
    let naps = naps_during(|| browser.work("start(spin)"));
    let profile = browser.call("Profiler.stop")["profile"].take();
    let nodes = profile["nodes"].as_array().unwrap();
    let hits = |name: &str| -> u64 {
        let named = nodes.iter().filter(|node| node["callFrame"]["functionName"] == name);
        named.map(|node| node["hitCount"].as_u64().unwrap()).sum()
    };
    let (spin, rest) = (hits("spin") as usize, hits("rest") as usize);
    assert!(spin + rest > 4 && (spin + rest) * 8 > naps, "{spin} and {rest}, {naps} naps");
    let samples = profile["samples"].as_array().unwrap();
    assert_eq!(samples.len(), profile["timeDeltas"].as_array().unwrap().len());

    let metrics = browser.call("Performance.getMetrics");
    let value = |name: &str| {
        let metrics = metrics["metrics"].as_array().unwrap();
        metrics.iter().find(|it| it["name"] == name).and_then(|it| it["value"].as_f64()).unwrap()
    };
    assert!(value("Nodes") >= 5. && value("JSHeapUsedSize") > 0. && value("LoadEventEnd") > 0.);

    // Loading the page again, from the start on.
    browser.call("Timeline.start");
    client.take_events();
    browser.view.reload();
    browser.wait_until("the new page", || {
        let events = client.take_events();
        events.iter().any(|event| event.method == "DOM.documentUpdated")
    });
    let answer = browser.try_call("Timeline.stop", json!({ "afterLoad": true })).unwrap();
    let recording = read(&answer).unwrap();
    let has = |kind: Kind, name: &str| {
        recording.entries.iter().any(|it| it.kind == kind && recording.name(it) == name)
    };
    assert!(has(Kind::Moment, "DOMContentLoaded") && has(Kind::Moment, "load"));
    let script = recording.entries.iter().find(|it| it.kind == Kind::Script);
    assert!(recording.detail(script.expect("the page's script")).ends_with("/work.js"));
}
