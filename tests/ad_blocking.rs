//! Checks that ads are blocked and hidden, what the user can allow, and that a page without ads
//! stays as it is. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sanderling::ad_block::AdBlocker;
use sanderling::ad_block::lists::{self, Folders};
use sanderling::extensions::Extensions;
use servo::{
    DevicePoint, InputEvent, JSValue, LoadStatus, MouseButton, MouseButtonAction, MouseButtonEvent,
    Preferences, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const LIST: &str = r#"
/ads/*
/ads/$popup
@@/ads/needed.js
/count.js$script,redirect=noop.js
##.advert
###top-banner
##div[id^="ad-slot-"]
##a[href^="https://ads.example/"]
##ad-box
##.fine
#@#.fine
127.0.0.1##.only-here
127.0.0.1###text:style(margin-top: 3px !important; color: red)
other.example##.only-there
##.broken:nonsense(
127.0.0.1##+js(set, wall.isOn, false)
127.0.0.1##+js(set-constant, detector, noopFunc)
127.0.0.1##+js(acs, document.createElement, find-blocker)
127.0.0.1##+js(aost, escape, /inlineScript/)
127.0.0.1##+js(aopw, stolen)
127.0.0.1##+js(aeld, /^test-(a|b)$/, wall)
127.0.0.1##+js(nostif, showWall(1\, 2))
127.0.0.1##+js(no-fetch-if, /detect/)
127.0.0.1##+js(prevent-innerHTML, *, /please allow ads/i)
127.0.0.1##+js(set-cookie-reload, supporter, 1)
127.0.0.1##+js(set-local-storage-item, supporter, true)
127.0.0.1##+js(ra, style, body[style*=overflow], stay)
127.0.0.1##+js(rmnt, script, /^[a-z]+\(['"]removed/)
127.0.0.1##+js(unknown, 1)
127.0.0.1##+js(youtube)
other.example##+js(set, notHere, 1)
"#;

/// Tests for ad blockers, as sites have them. What a filter ends adds nothing.
const TESTS: &str = r#"<!DOCTYPE html><title>tests</title><body><p id="box"></p>
<script>const results = [], add = (name) => results.push(name), quiet = [];
    onerror = (message) => add("error " + message);</script>
<script>wall = { isOn: true }; add("wall " + wall.isOn); add("cookie " + document.cookie);
    add("stored " + localStorage.supporter); add("elsewhere " + typeof notHere);
    detector = () => add("detector"); detector();</script>
<script>/* find-blocker */ document.createElement("div"); add("found");</script>
<script>document.createElement("div"); add("made");</script>
<script>escape("x"); add("escaped");</script>
<script>stolen = 1; add("stole");</script>
<script>add("removed");</script>
<script>const late = document.createElement("script"); late.textContent = "add('removed late')";
    document.head.append(late); add("after");</script>
<script>
    const wallHandler = () => add("wall event"), goodHandler = () => add("good event");
    for (const type of ["test-a", "test-c"]) addEventListener(type, wallHandler);
    addEventListener("test-a", goodHandler);
    dispatchEvent(new Event("test-a")); dispatchEvent(new Event("test-c"));
    function showWall() { add("shown"); }
    setTimeout(() => showWall(1, 2)); setTimeout(() => add("timer"));
    box.innerHTML = "Please allow ads"; add("box " + box.innerHTML);
    box.innerHTML = "fine"; add("box " + box.innerHTML);
    document.body.style.overflow = "hidden";
    add("native " + setTimeout.toString().includes("[native code]"));
    fetch("/detect.gif").then((answer) => answer.text())
        .then((text) => { add("fetched " + text.length); window.isDone = true; });
</script>"#;

/// A player like YouTube's, where ads play in the same element as the video.
const VIDEOS: &str = r#"<!DOCTYPE html><title>videos</title>
<body><div id="player"><video id="video"></video>
<button class="ytp-skip-ad-button" onclick="skips++"></button></div><video id="other"></video>
<script>
    let skips = 0;
    const results = [];
    const show = (media, duration, className, time = 1) => {
        player.className = "html5-video-player " + className;
        for (const [name, value] of [["duration", duration], ["currentTime", time]]) {
            Object.defineProperty(media, name, { value, writable: true, configurable: true });
        }
        media.dispatchEvent(new Event("timeupdate"));
        const notes = player.querySelectorAll(".sanderling-ad-note").length;
        results.push([media.currentTime, media.muted, media.playbackRate, skips, notes].join());
    };
    video.playbackRate = 1.5;
    show(video, 60, "");
    show(video, 30, "ad-showing");
    show(video, 15, "ad-showing");
    show(video, 60, "", 0);
    show(video, 60, "");
    video.muted = true;
    show(video, 3000, "ad-showing");
    show(video, 3000, "");
    show(other, 30, "ad-showing");
    video.dispatchEvent(new Event("timeupdate"));
</script>"#;

const PAGE: &str = r#"<!DOCTYPE html><title>page</title>
<script>const events = [];</script>
<p class="text" id="text">Text</p>
<div class="big advert" id="by-class">Ad</div>
<div id="top-banner">Ad</div>
<div id="ad-slot-3">Ad</div>
<a href="https://ads.example/click" id="by-link">Ad</a>
<a href="https://example.com/" id="link">Link</a>
<ad-box id="by-name">Ad</ad-box>
<div class="fine" id="fine">Not an ad</div>
<div class="only-here" id="here">Ad</div>
<div class="only-there" id="there">Not an ad</div>
<img src="/ads/banner.gif" id="image" onerror="events.push('image')">
<img src="/picture.gif" id="picture">
<iframe src="/ads/frame.html" id="frame" onload="events.push('frame')"></iframe>
<iframe src="/frame.html" id="other-frame"></iframe>
<script src="/ads/first.js" onerror="events.push('script')"></script>
<script src="/ads/needed.js"></script>
<script src="/count.js" onload="events.push('empty')"></script>
"#;

/// One transparent pixel.
const IMAGE: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff!\xf9\x04\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

type Log = Arc<Mutex<Vec<String>>>;

fn serve(log: Log) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let log = log.clone();
            thread::spawn(move || answer(stream.unwrap(), &log));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream, log: &Log) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let Some(path) = first.split(' ').nth(1) else {
        return Ok(());
    };
    log.lock().unwrap().push(path.to_owned());
    let (kind, body) = match path {
        "/" => ("text/html", PAGE.as_bytes()),
        "/watch" => ("text/html", VIDEOS.as_bytes()),
        "/tests" => ("text/html", TESTS.as_bytes()),
        _ if path.ends_with(".html") => ("text/html", &b"<p>frame"[..]),
        _ if path.ends_with(".js") => (
            "text/javascript",
            &b"events.push(document.currentScript.src.split('/').pop())"[..],
        ),
        _ => ("image/gif", IMAGE),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

/// A folder that is gone at the end.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let name = format!("sanderling-ad-blocking-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
    log: Log,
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

    fn reload(&self) {
        self.log.lock().unwrap().clear();
        self.page.is_loaded.set(false);
        self.webview.reload();
        self.wait_until("reload", || self.page.is_loaded.get());
    }

    fn evaluate(&self, script: &str) -> String {
        let result = Rc::new(RefCell::new(None));
        let result_in_callback = result.clone();
        self.webview
            .evaluate_javascript(format!("String({script})"), move |value| {
                *result_in_callback.borrow_mut() = Some(value);
            });
        self.wait_until("script", || result.borrow().is_some());
        match result.borrow_mut().take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{other:?}: {script}"),
        }
    }

    /// The ids of the elements that take no space.
    fn hidden(&self) -> String {
        self.evaluate(
            "[...document.querySelectorAll('[id]')]
                .filter((element) => !element.getClientRects().length)
                .map((element) => element.id).join(' ')",
        )
    }

    /// The blocked addresses that were asked for all the same.
    fn asked_for_ads(&self) -> Vec<String> {
        let mut ads = self.log.lock().unwrap().clone();
        ads.retain(|path| path.starts_with("/ads/") || path == "/count.js");
        ads.sort();
        ads.dedup();
        ads
    }
}

#[test]
fn ads_are_blocked_and_hidden() {
    let folder = Folder::new();
    // A short one would count as broken.
    let filler = "! filler\n".repeat(10_000);
    let list = format!("[Adblock Plus 2.0]\n! Version: 202601010000\n{filler}{LIST}");
    fs::write(folder.0.join("easylist.txt"), list).unwrap();

    let blocker = Arc::new(AdBlocker::default());
    blocker.choose(true, []);
    let folders = Folders {
        program: Some(folder.0.clone()),
        data: None,
    };
    lists::load(&blocker, &folders);
    let extensions = Extensions::new(folder.0.join("extensions"), "en-US".into());
    extensions.set_ad_blocker(blocker.clone());
    servo::page_filter::set(Some(blocker.clone()));

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            // The proxies of some computers do not reach this one.
            network_http_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let log = Log::default();
    let page = Rc::new(Page::default());
    let url = serve(log.clone());
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(url)
        .build();
    let browser = Browser {
        servo,
        webview,
        page,
        log,
    };
    browser.wait_until("page load", || browser.page.is_loaded.get());
    let expect_ads_gone = || {
        assert_eq!(
            browser.hidden(),
            "by-class top-banner ad-slot-3 by-link by-name here image frame"
        );
        assert_eq!(
            browser.evaluate("getComputedStyle(document.querySelector('#text')).marginTop"),
            "3px"
        );
        // The empty answer counts as a script that has loaded.
        assert_eq!(
            browser.evaluate("events.toSorted().join(' ')"),
            "empty frame image needed.js script"
        );
        assert_eq!(browser.asked_for_ads(), ["/ads/needed.js"]);
        assert_eq!(blocker.blocked(browser.webview.id()), 4);
    };
    expect_ads_gone();

    // What scripts add later, and what gets another class.
    browser.evaluate(
        "document.body.insertAdjacentHTML('beforeend', '<b class=advert id=later>Ad</b>')",
    );
    assert!(browser.hidden().ends_with(" later"));
    browser.evaluate("document.querySelector('#link').id = 'ad-slot-9'");
    // Only a `div` is hidden by that name.
    assert!(!browser.hidden().contains("ad-slot-9"));
    // Pages cannot see the styles that hide.
    assert_eq!(browser.evaluate("document.styleSheets.length"), "0");
    let request =
        "fetch('/ads/x').then(() => window.answer = 'came', () => window.answer = 'blocked')";
    browser.evaluate(request);
    browser.wait_until("the answer", || {
        browser.evaluate("window.answer") != "undefined"
    });
    assert_eq!(browser.evaluate("window.answer"), "blocked");
    assert_eq!(blocker.blocked(browser.webview.id()), 5);

    // The page behind a link is fetched when the button goes down. That opens nothing yet, so what
    // is known about this page stays.
    browser.evaluate(
        "document.body.insertAdjacentHTML('beforeend',
            '<a href=/next.html style=\"position:fixed;inset:0;z-index:9\">Next</a>')",
    );
    // The mouse can only press what has been painted.
    let painted = Instant::now() + Duration::from_millis(500);
    browser.wait_until("the link", || Instant::now() > painted);
    let point = DevicePoint::new(350.0, 5.0);
    let press = MouseButtonEvent::new(MouseButtonAction::Down, MouseButton::Primary, point.into());
    browser
        .webview
        .notify_input_event(InputEvent::MouseButton(press));
    browser.wait_until("the page behind the link", || {
        let log = browser.log.lock().unwrap();
        log.iter().any(|path| path == "/next.html")
    });
    assert_eq!(blocker.blocked(browser.webview.id()), 5);

    // The same page with ads allowed on its site, then with all of it off, then on again.
    let expect_ads = || {
        assert_eq!(browser.hidden(), "");
        assert_eq!(
            browser.asked_for_ads(),
            [
                "/ads/banner.gif",
                "/ads/first.js",
                "/ads/frame.html",
                "/ads/needed.js",
                "/count.js"
            ]
        );
        assert_eq!(blocker.blocked(browser.webview.id()), 0);
    };
    let site = sanderling::ad_block::site(&browser.webview.url().unwrap()).unwrap();
    blocker.choose(true, [site]);
    browser.reload();
    expect_ads();
    blocker.choose(true, []);
    browser.reload();
    expect_ads_gone();
    blocker.choose(false, []);
    browser.reload();
    expect_ads();

    // Pages that test for ad blockers.
    blocker.choose(true, []);
    browser.page.is_loaded.set(false);
    let url = browser.webview.url().unwrap();
    browser.webview.load(url.join("/tests").unwrap());
    browser.wait_until("the tests", || browser.page.is_loaded.get());
    browser.wait_until("the results", || {
        browser.evaluate("window.isDone && results.includes('timer')") == "true"
    });
    let results = browser.evaluate("results.toSorted().join('|')");
    assert_eq!(
        results,
        "after|box |box fine|cookie supporter=1|elsewhere undefined|fetched 0|good event|made\
         |native true|stored true|timer|wall event|wall false"
    );
    assert_eq!(
        browser.evaluate("document.body.hasAttribute('style')"),
        "false"
    );

    // Videos with ads in them.
    browser.page.is_loaded.set(false);
    browser.webview.load(url.join("/watch").unwrap());
    browser.wait_until("the videos", || browser.page.is_loaded.get());
    // The time, whether there is no sound, the speed, how often "Skip" was pressed, and
    // whether a note says why there is a wait.
    let expected = [
        "1,false,1.5,0,0",
        "29.9,true,1.5,1,1",
        "14.9,true,1.5,2,1",
        // YouTube has not sent the video yet.
        "0,false,1.5,2,1",
        "1,false,1.5,2,0",
        "1,true,16,3,1",
        "1,true,1.5,3,0",
        "1,false,1,3,0",
    ];
    assert_eq!(browser.evaluate("results.join('|')"), expected.join("|"));

    browser.page.is_loaded.set(false);
    browser.webview.load(url);
    browser.wait_until("the first page again", || browser.page.is_loaded.get());

    // How new lists arrive.
    let downloader = browser.servo.network_manager().downloader();
    let address = browser.webview.url().unwrap().join("/picture.gif").unwrap();
    let get = thread::spawn(move || {
        [IMAGE.len(), IMAGE.len() - 1].map(|largest| downloader.get(address.clone(), largest))
    });
    browser.wait_until("the downloads", || get.is_finished());
    assert_eq!(get.join().unwrap(), [Some(IMAGE.to_vec()), None]);
}
