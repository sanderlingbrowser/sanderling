//! Checks the Navigation API: a page takes over what links, scripts and the back button do, and
//! knows the pages of its site that lie around it in the history.

use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::engine;
use servo::{
    LoadStatus, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Its script writes what happens into the title.
const APP: &str = r#"<!DOCTYPE html><a href="/app/shoes">Shoes</a><script>
    (async () => {
        const said = [];
        const place = () => location.pathname.split("/").pop();
        const once = (target, name) => new Promise(done =>
            target.addEventListener(name, done, { once: true }));
        const seen = (what, found, wanted) => {
            [found, wanted] = [JSON.stringify(found), JSON.stringify(wanted)];
            if (found !== wanted) said.push(`${what}: ${found}, not ${wanted}`);
        };
        try {
            await new Promise(done => addEventListener("load", () => setTimeout(done)));
            let events = [];
            navigation.onnavigate = event => {
                events.push(event.navigationType, event.canIntercept, event.hashChange, event.info);
                if (!event.canIntercept || event.hashChange) return;
                event.intercept({ handler: async () => { events.push("at " + place()); } });
            };
            navigation.oncurrententrychange = event =>
                events.push("from " + new URL(event.from.url).pathname.split("/").pop());

            // A link.
            let done = once(navigation, "navigatesuccess");
            document.querySelector("a").click();
            await done;
            seen("link", events, ["push", true, false, null, "from app", "at shoes"]);

            // A script, with data for the event and for the entry.
            events = [];
            const { committed, finished } =
                navigation.navigate("/app/hats", { info: "why", state: { size: 3 } });
            const entry = await committed;
            await finished;
            seen("script", events, ["push", true, false, "why", "from shoes", "at hats"]);
            seen("state", entry.getState(), { size: 3 });
            seen("entry", entry === navigation.currentEntry, true);
            const all = navigation.entries().slice(-3);
            seen("entries", all.map(entry => new URL(entry.url).pathname),
                ["/app", "/app/shoes", "/app/hats"]);

            // Back, by the API and as the button does it.
            events = [];
            await navigation.back({ info: "back" }).finished;
            seen("back", events, ["traverse", true, false, "back", "from hats", "at shoes"]);
            events = [];
            done = once(navigation, "navigatesuccess");
            history.back();
            await done;
            seen("history.back()", events,
                ["traverse", true, false, null, "from shoes", "at app"]);
            seen("ways", [navigation.canGoForward, navigation.currentEntry === all[0]], [true, true]);

            // A jump over several entries.
            await navigation.traverseTo(all[2].key).finished;
            seen("traverseTo", [place(), navigation.currentEntry.getState()], ["hats", { size: 3 }]);

            // A refusal, and a handler that fails.
            navigation.onnavigate = event => event.preventDefault();
            let problem = await navigation.navigate("/app/coats").finished.catch(error => error.name);
            seen("refused", [problem, place()], ["AbortError", "hats"]);
            navigation.onnavigate = event => event.intercept({ handler: () => Promise.reject(Error("no")) });
            const failed = once(navigation, "navigateerror");
            problem = await navigation.navigate("/app/coats").finished.catch(error => error.message);
            seen("failed", [problem, (await failed).message, place()], ["no", "Error: no", "coats"]);

            // Older ways are heard of too.
            events = [];
            navigation.onnavigate = event => events.push(event.navigationType, event.destination.sameDocument);
            history.replaceState(null, "", "/app/ties");
            location.hash = "blue";
            seen("older ways", events, ["replace", true, "from coats", "push", true, "from ties"]);
            navigation.updateCurrentEntry({ state: "kept" });
            navigation.onnavigate = navigation.oncurrententrychange = null;
        } catch (error) {
            said.push(String(error));
        }
        document.title = said.length ? said.join("; ") : "good";
    })();
    </script>"#;

/// Reached from the page above: knows its entries, though it is another document.
const NEXT: &str = r#"<!DOCTYPE html><script>
    addEventListener("load", () => setTimeout(() => {
        const entries = navigation.entries();
        const before = entries[navigation.currentEntry.index - 1];
        document.title = JSON.stringify([
            before.url.split("/").pop(), before.getState(), before.sameDocument,
            navigation.canGoBack, navigation.activation?.navigationType,
        ]);
    }));
    </script>"#;

/// Pages in a frame, whose history is gone back in. All but one of them are loaded again.
const FRAMES: &str = r#"<!DOCTYPE html><iframe src="/app-less?0"></iframe><script>
    (async () => {
        const frame = document.querySelector("iframe");
        const shown = () => new Promise(done =>
            frame.addEventListener("load", () => setTimeout(done), { once: true }));
        const found = [];
        await shown();
        for (const page of [1, 2]) {
            const next = shown();
            frame.contentWindow.location.search = page;
            await next;
        }
        for (const _ of [1, 2]) {
            const next = shown();
            frame.contentWindow.history.back();
            await next;
            found.push(frame.contentDocument.URL.split("?")[1]);
        }
        document.title = "frames " + found;
    })();
    </script>"#;

fn answer(stream: TcpStream) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    let _ = reader.read_line(&mut first);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
    }
    let body = match first.split(' ').nth(1).unwrap_or_default() {
        "/next" => NEXT,
        "/frames" => FRAMES,
        path if path.starts_with("/app-less") => "<p>A page</p>",
        _ => APP,
    };
    let _ = write!(
        reader.get_mut(),
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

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

fn wait_for_title(servo: &Servo, webview: &WebView, done: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let title = webview.page_title().unwrap_or_default();
        if done(&title) {
            return title;
        }
        assert!(Instant::now() < deadline, "timed out, the title is {title:?}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn pages_can_take_over_navigations() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(|| answer(stream));
        }
    });

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 300)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(engine::preferences(false))
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(Url::parse(&format!("{site}/app")).unwrap())
        .build();
    let title = wait_for_title(&servo, &webview, |title| !title.is_empty());
    assert_eq!(title, "good");

    webview.load(Url::parse(&format!("{site}/next")).unwrap());
    let title = wait_for_title(&servo, &webview, |title| title.starts_with('['));
    assert_eq!(title, r##"["ties#blue","kept",false,true,"push"]"##);

    // Back to the first page, over the history of the browser's own button.
    webview.go_back(1);
    let title = wait_for_title(&servo, &webview, |title| !title.starts_with('['));
    assert_eq!(title, "good");

    webview.load(Url::parse(&format!("{site}/frames")).unwrap());
    let title = wait_for_title(&servo, &webview, |title| title.starts_with("frames"));
    assert_eq!(title, "frames 1,0");
}
