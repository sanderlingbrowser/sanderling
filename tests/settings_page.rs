//! Checks that web pages cannot reach the browser's page with the settings, in any way there is.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use sanderling::bench;

/// It has loaded only when the picture has come, which the server holds back until the page is done.
/// The title is read a fixed time after that, and some computers are slow.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><body><img src="/held"><script>
const failures = [];
const SETTINGS = "sanderling://settings/";
const REPORT = "sanderling://report/";
const WELCOME = "sanderling://welcome/";
const refused = async (what, attempt) => {
    try {
        failures.push(`${what}: ${await attempt()}`);
    } catch {}
};
const element = (name, set) => new Promise((done, fail) => {
    const element = document.createElement(name);
    element.onload = () => done("loaded");
    element.onerror = fail;
    set(element);
    document.body.append(element);
});
(async () => {
    const question = SETTINGS + "_ask?" + encodeURIComponent('"get"');
    await refused("fetch", async () => (await fetch(question)).text());
    await refused("no-cors", async () => (await fetch(question, { mode: "no-cors" })).type);
    await refused("request", () => new Promise((done, fail) => {
        const request = new XMLHttpRequest();
        request.onload = () => done(request.responseText);
        request.onerror = fail;
        request.open("GET", question);
        request.send();
    }));
    await refused("script", () => element("script", script => script.src = SETTINGS + "page.js"));
    await refused("style", () => element("link", link => {
        link.rel = "stylesheet";
        link.href = SETTINGS + "page.css";
    }));
    await refused("report", async () => (await fetch("sanderling://report/_ask?%7B%22get%22%3A0%7D")).text());
    await refused("reader", async () => (await fetch("sanderling://reader/_ask?%22get%22")).text());
    await refused("picture of the reader", () => element("img", image => image.src = "sanderling://reader/page.css"));
    try { if (open("sanderling://reader/?https://example.com/")) failures.push("window for reading"); } catch {}
    await refused("focus", async () => (await fetch("sanderling://focus/_ask?%22get%22")).text());
    try { if (open("sanderling://focus/")) failures.push("window for focusing"); } catch {}
    await refused("memory", async () => (await fetch("sanderling://memory/_ask?%22list%22")).text());
    try { if (open("sanderling://memory/")) failures.push("window for memory"); } catch {}
    await refused("what is new", async () => (await fetch("sanderling://whats-new/notes.json")).text());
    await refused("model", async () => (await fetch("sanderling://model/data/water-molecule")).text());
    await refused("welcome", async () => (await fetch(WELCOME + "_ask?%22get%22")).text());
    await refused("script of the welcome", () => element("script", script => script.src = WELCOME + "model.js"));
    try { if (open(WELCOME)) failures.push("window for somebody new"); } catch {}
    try { if (open(SETTINGS)) failures.push("window"); } catch {}
    try { if (open(REPORT)) failures.push("window for reports"); } catch {}
    const worker = new Worker(URL.createObjectURL(new Blob([
        `fetch(${JSON.stringify(question)}).then(() => postMessage("read"), () => postMessage(""))`
    ])));
    const read = await new Promise(done => worker.onmessage = event => done(event.data));
    if (read) failures.push("worker");
    document.title = failures.join(" | ") || "settings are safe";
    fetch("/done");
})();
// These would keep the page from ever having loaded. If one of them worked, the title would change.
addEventListener("load", async () => {
    const frame = document.createElement("iframe");
    frame.src = SETTINGS;
    document.body.append(frame);
    await new Promise(done => setTimeout(done, 500));
    let isOpen = Boolean(window[0]?.refresh);
    try { isOpen ||= Boolean(frame.contentDocument?.getElementById("parts")); } catch {}
    if (isOpen) document.title = "frame";
    for (const page of [REPORT, WELCOME]) {
        location.href = page;
        await new Promise(done => setTimeout(done, 300));
    }
    location.href = SETTINGS;
});
</script>"#;

/// Whether the page is done.
type Done = Arc<(Mutex<bool>, Condvar)>;

fn answer(mut stream: TcpStream, done: &Done) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let (is_done, changed) = &**done;
    if first.starts_with("GET /done ") {
        *is_done.lock().unwrap() = true;
        changed.notify_all();
    } else if first.starts_with("GET /held ") {
        drop(changed.wait_while(is_done.lock().unwrap(), |is_done| !*is_done));
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{PAGE}",
        PAGE.len()
    )
}

#[test]
fn pages_cannot_reach_the_settings() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let done = Done::default();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let done = done.clone();
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(|stream| answer(stream, &done)));
        }
    });
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, &url).unwrap();
    assert_eq!(result.title.as_deref(), Some("settings are safe"));
}

/// The other test means nothing if the page does not work at all.
#[test]
fn the_browser_opens_the_settings() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, "sanderling://settings/privacy").unwrap();
    let title = Some("Settings - Privacy and security");
    assert_eq!(result.title.as_deref(), title);
}

/// It only gets its title once it has read its notes.
#[test]
fn the_browser_opens_what_is_new() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, "sanderling://whats-new/?new=2").unwrap();
    let title = result.title.unwrap_or_default();
    assert!(title.starts_with("What's new in Sanderling: "), "{title}");
}

/// It only gets its title once the browser has answered it.
#[test]
fn the_browser_opens_the_page_for_reports() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, "sanderling://report/?problem=1").unwrap();
    assert_eq!(result.title.as_deref(), Some("Report a problem to Sanderling"));
}

/// It only gets its title once it has read the triangles of its model. This is off until the release
/// that is about 3D, see `IS_ON` in `src/model_page/mod.rs`.
#[test]
fn the_browser_opens_no_model_yet() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, "sanderling://model/water-molecule");
    let title = result.ok().and_then(|result| result.title);
    assert_ne!(title.as_deref(), Some("Water molecule in 3D"));
}

/// Off until then too, see `IS_ON` in `src/maps.rs`.
#[test]
fn the_browser_opens_no_walk_yet() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, "sanderling://walk/?map=1");
    let title = result.ok().and_then(|result| result.title);
    assert_ne!(title.as_deref(), Some("Walk in a map"));
}

#[test]
fn the_browser_opens_the_welcome() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, "sanderling://welcome/").unwrap();
    assert_eq!(result.title.as_deref(), Some("Welcome to Sanderling"));
}

/// It only gets its title once the browser has answered it.
#[test]
fn the_browser_opens_the_memory_of_sites() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, "sanderling://memory/").unwrap();
    assert_eq!(result.title.as_deref(), Some("Memory used by sites"));
}
