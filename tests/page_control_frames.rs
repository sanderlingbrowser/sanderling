//! Checks what an extension that controls a page does not get: cookies in what the network says,
//! those of other sites, scripts that stand still, and anything of another extension's frame.
//! Starts the browser with a window, so it needs a screen.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

const PAGE: &str = "<!DOCTYPE html><title>Page</title><p>Text<iframe src=OTHER/inside></iframe>";

/// The extension whose frame is in the page.
const OWNER: &str = r#"
    let frame;
    addEventListener("add", () => {
        frame = document.createElement("iframe");
        frame.src = chrome.runtime.getURL("frame.html");
        document.body.append(frame);
    });
    addEventListener("remove", () => frame.remove());
"#;
const FRAME: &str = r#"
    console.log("private words");
    const id = setInterval(() => {
        document.body.append("private text");
        fetch("SITE/private-request");
    }, 50);
"#;

/// The one that controls it.
const CONTROL: &str = r#"
    const events = [];
    chrome.debugger.onEvent.addListener((_, method, params) => events.push({ method, params }));
    const pause = (time) => new Promise((done) => setTimeout(done, time));
    (async () => {
        const say = {};
        let tab;
        while (tab?.status !== "complete") {
            await pause(100);
            [tab] = await chrome.tabs.query({ url: "SITE/*" });
        }
        const target = { tabId: tab.id };
        await chrome.debugger.attach(target, "1.3");
        const ask = (method, params) => chrome.debugger.sendCommand(target, method, params);
        const error = (method, params) =>
            ask(method, params).then(() => "worked", ({ message }) => message);
        const run = async (expression) =>
            (await ask("Runtime.evaluate", { expression, awaitPromise: true })).result.value;
        const send = (name) => chrome.scripting.executeScript({
            target, func: (name) => void dispatchEvent(new Event(name)), args: [name],
        });
        for (const domain of ["Page", "Runtime", "DOM", "Network"]) await ask(domain + ".enable");

        // The page's own.
        say.fetched = await run("fetch('/data').then((answer) => answer.text())");
        await pause(300);
        const of = (method) => events.filter((event) => event.method === "Network." + method);
        const isData = ({ params }) => params.request.url.endsWith("/data");
        const { requestId } = of("requestWillBeSent").find(isData).params;
        say.body = (await ask("Network.getResponseBody", { requestId })).body;
        say.unknownBody = await error("Network.getResponseBody", { requestId: "1.1" });
        const headers = of("requestWillBeSentExtraInfo").find(({ params }) => params.requestId === requestId);
        say.headers = Object.keys(headers.params.headers).map((name) => name.toLowerCase());
        say.cookies = (await ask("Network.getCookies", { urls: ["OTHER/"] })).cookies.map(({ name }) => name);
        say.debugger = [
            await error("Debugger.enable"),
            await error("Runtime.getProperties", { objectId: "debugger:1.1.1" }),
            await error("Runtime.evaluate", { expression: "1", storageKey: "OTHER" }),
        ];

        // While the frame is there.
        const { root } = await ask("DOM.getDocument");
        await send("add");
        for (let turn = 0; turn < 100 && (await error("Runtime.evaluate", { expression: "1" })) === "worked"; turn++)
            await pause(50);
        await pause(500);
        say.refused = [
            await error("Runtime.evaluate", { expression: "1" }),
            await error("DOM.describeNode", { nodeId: root.nodeId }),
            await error("Network.getResponseBody", { requestId }),
            await error("Network.getCookies"),
            await error("Page.captureScreenshot"),
            await error("Input.dispatchMouseEvent", { type: "mousePressed", x: 9, y: 9, button: "left" }),
        ];

        // And after it.
        await send("remove");
        for (let turn = 0; turn < 100 && say.after !== "worked"; turn++) {
            await pause(50);
            say.after = await error("Runtime.evaluate", { expression: "1" });
        }
        say.events = JSON.stringify(events);
        await fetch("SITE/report", { method: "POST", body: JSON.stringify(say) });
    })().catch((error) => fetch("SITE/report", { method: "POST", body: JSON.stringify({ error: error.message }) }));
"#;

enum Asked {
    Report(Value),
    Private,
}

/// `other` is the address of the second site, if this is the first.
fn serve(other: Option<String>, news: Sender<Asked>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let (other, news) = (other.clone(), news.clone());
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(|stream| answer(stream, other, &news)));
        }
    });
    port
}

fn answer(
    mut stream: TcpStream,
    other: Option<String>,
    news: &Sender<Asked>,
) -> std::io::Result<()> {
    let mut input = BufReader::new(stream.try_clone()?);
    let (mut first, mut length) = (String::new(), 0);
    input.read_line(&mut first)?;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? <= 2 {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let path = first.split(' ').nth(1).unwrap_or_default();
    if path == "/report" && length > 0 {
        let mut body = vec![0; length];
        input.read_exact(&mut body)?;
        let _ = news.send(Asked::Report(serde_json::from_slice(&body).unwrap()));
    } else if path == "/private-request" {
        let _ = news.send(Asked::Private);
    }
    let cookie = if other.is_some() { "own" } else { "other" };
    let page = match (path, other) {
        ("/data", _) => "some data".to_owned(),
        (_, Some(other)) => PAGE.replace("OTHER", &other),
        (_, None) => "<title>Other</title>".to_owned(),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
         Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: *\r\n\
         Set-Cookie: {cookie}=secret; Path=/; HttpOnly; Max-Age=999\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

#[test]
fn control_ends_at_what_is_not_the_extensions() {
    let (sender, news) = mpsc::channel();
    let other = format!("http://localhost:{}", serve(None, sender.clone()));
    let site = format!("http://127.0.0.1:{}", serve(Some(other.clone()), sender));
    let folder = format!("sanderling-control-frames-{}", std::process::id());
    let folder = std::env::temp_dir().join(folder);
    let _ = fs::remove_dir_all(&folder);
    let write = |name: &str, manifest: Value, files: &[(&str, &str)]| {
        let folder = folder.join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("manifest.json"), manifest.to_string()).unwrap();
        for (name, text) in files {
            let text = text.replace("SITE", &site).replace("OTHER", &other);
            fs::write(folder.join(name), text).unwrap();
        }
        folder
    };
    let owner = json!({
        "manifest_version": 3, "name": "Owner", "version": "1",
        "host_permissions": ["http://127.0.0.1/*"],
        "content_scripts": [{ "matches": ["http://127.0.0.1/*"], "js": ["content.js"] }],
        "web_accessible_resources": [{ "resources": ["*"], "matches": ["<all_urls>"] }],
    });
    let files = [
        ("content.js", OWNER),
        (
            "frame.html",
            "<!DOCTYPE html><body><script src=frame.js></script>",
        ),
        ("frame.js", FRAME),
    ];
    let owner = write("owner", owner, &files);
    let control = json!({
        "manifest_version": 3, "name": "Control", "version": "1",
        "permissions": ["debugger", "tabs", "scripting"],
        "host_permissions": ["http://127.0.0.1/*"],
        "background": { "service_worker": "background.js" },
    });
    let control = write("control", control, &[("background.js", CONTROL)]);

    let data = folder.join("data");
    let mut browser = Command::new(env!("CARGO_BIN_EXE_sanderling"))
        .arg("--extension")
        .arg(owner)
        .arg("--extension")
        .arg(control)
        .arg(format!("{site}/"))
        .env("XDG_DATA_HOME", &data)
        .env("SANDERLING_USAGE", "0")
        .spawn()
        .unwrap();
    let mut private = 0;
    let said = loop {
        match news.recv_timeout(Duration::from_secs(40)) {
            Ok(Asked::Report(said)) => break Ok(said),
            Ok(Asked::Private) => private += 1,
            Err(error) => break Err(error),
        }
    };
    let _ = browser.kill();
    let _ = browser.wait();
    let _ = fs::remove_dir_all(folder);
    let said = said.unwrap();
    assert_eq!(said["error"], Value::Null);

    assert_eq!(
        (&said["fetched"], &said["body"]),
        (&json!("some data"), &json!("some data"))
    );
    assert!(
        said["unknownBody"]
            .as_str()
            .unwrap()
            .contains("No resource"),
        "{said}"
    );
    let headers = said["headers"].as_array().unwrap();
    assert!(
        !headers.is_empty() && !headers.contains(&json!("cookie")),
        "{headers:?}"
    );
    assert_eq!(said["cookies"], json!(["own"]));
    for error in said["debugger"].as_array().unwrap() {
        assert!(error.as_str().unwrap().contains("does not let"), "{error}");
    }

    assert!(private > 0, "the frame has asked for something");
    for error in said["refused"].as_array().unwrap() {
        assert!(
            error.as_str().unwrap().contains("different extension"),
            "{said}"
        );
    }
    assert_eq!(said["after"], "worked");
    let events = said["events"].as_str().unwrap();
    for hidden in ["private", "chrome-extension:", "secret"] {
        let place = events.find(hidden);
        let around = place.map(|at| &events[at.saturating_sub(300)..(at + 100).min(events.len())]);
        assert_eq!(around, None, "{hidden}");
    }
}
