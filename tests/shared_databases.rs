//! Checks that a page which is gone, or only kept for going back, does not hold up the databases
//! that other pages want. All in one test, because a process can have only one Servo.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};
use std::{fs, thread};

use servo::{
    Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The path says what the page does.
const PAGE: &str = r#"<!DOCTYPE html><body>page<script>
const result = (request) => new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
});
function open(name, change = (database) => database.createObjectStore("things")) {
    const request = indexedDB.open(name);
    request.onupgradeneeded = () => change(request.result, request.transaction);
    return result(request);
}
const forever = (store) => store.get(1).onsuccess = () => forever(store);
const at = {
    // Has a change under way in one database, is making another, and only has a third one open.
    async "/hold"() {
        const store = (await open("changed")).transaction("things", "readwrite").objectStore("things");
        await result(store.put("unfinished", 1));
        forever(store);
        await open("open");
        await new Promise((resolve) => open("made", (database) => {
            forever(database.createObjectStore("never"));
            resolve();
        }));
        return "holding";
    },
    async "/want"() {
        const done = Promise.all([
            open("changed").then((database) =>
                result(database.transaction("things", "readwrite").objectStore("things").count())),
            open("made").then((database) => [...database.objectStoreNames]),
            result(indexedDB.deleteDatabase("open")).then(() => "deleted"),
        ]);
        done.then((all) => document.title = JSON.stringify(all));
        return "waiting";
    },
    async "/open"() {
        window.kept = await open("left");
        onpageshow = ({ persisted }) => document.title = persisted ? "kept" : "loaded again";
        return "open";
    },
    async "/delete"() {
        const request = indexedDB.deleteDatabase("left");
        request.onblocked = () => document.title = "blocked";
        const { oldVersion, newVersion } = await new Promise((resolve) => request.onsuccess = resolve);
        return `deleted ${oldVersion} ${newVersion}`;
    },
    async "/other"() { return "other"; },
};
at[location.pathname]().then((title) => document.title = title, (error) => document.title = String(error));
</script>"#;

#[derive(Default)]
struct Page {
    title: RefCell<String>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        *self.title.borrow_mut() = title.unwrap_or_default();
    }

    fn notify_new_frame_ready(&self, view: WebView) {
        view.paint();
    }
}

struct Tab<'a> {
    servo: &'a Servo,
    base: Url,
    page: Rc<Page>,
    view: WebView,
}

impl Tab<'_> {
    fn wait_for(&self, title: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while *self.page.title.borrow() != title {
            let now = self.page.title.borrow();
            assert!(Instant::now() < deadline, "{now:?} instead of {title:?}");
            drop(now);
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn load(&self, path: &str) {
        self.view.load(self.base.join(path).unwrap());
    }
}

fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                    PAGE.len()
                );
            });
        }
    });
    Url::parse(&url).unwrap()
}

fn page_processes() -> Vec<String> {
    let threads = fs::read_dir("/proc/self/task").unwrap();
    let children = threads
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .collect::<String>();
    children
        .split_whitespace()
        // There is also one that talks to servers.
        .filter(|process| {
            let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
            String::from_utf8_lossy(&arguments).contains("--content-process")
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn pages_that_are_gone_hold_nobody_up() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    let base = serve();
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            // Otherwise the browser ends with the page that crashes.
            hard_fail: false,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_indexeddb_enabled: true,
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            // As in the browser.
            session_history_max_length: 1,
            ..Preferences::default()
        })
        .build();
    let open = |path: &str, title: &str| {
        let page = Rc::new(Page::default());
        let view = WebViewBuilder::new(&servo, context.clone())
            .delegate(page.clone())
            .url(base.join(path).unwrap())
            .build();
        let tab = Tab {
            servo: &servo,
            base: base.clone(),
            page,
            view,
        };
        tab.wait_for(title);
        tab
    };

    // The process of a page crashes.
    let _holding = open("/hold", "holding");
    let holding = page_processes();
    let wanting = open("/want", "waiting");
    assert!(
        page_processes().len() > holding.len(),
        "one process for both"
    );
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    wanting.wait_for("waiting");
    let killed = Command::new("kill").arg("-9").args(holding).status();
    assert!(killed.unwrap().success());
    wanting.wait_for(r#"[0,["things"],"deleted"]"#);

    // A page with a database open is kept for going back, until another page wants the database.
    let tab = open("/open", "open");
    tab.load("/other");
    tab.wait_for("other");
    tab.view.go_back(1);
    tab.wait_for("kept");
    tab.load("/delete");
    tab.wait_for("deleted 1 null");

    // The page has not answered while it was shown, and is left then.
    tab.load("/open");
    tab.wait_for("open");
    let deleting = open("/delete", "blocked");
    tab.load("/other");
    deleting.wait_for("deleted 1 null");
}
