//! Checks the Cache API as a page sees it: storing and finding responses, what cannot be stored, that
//! all of it is there after a reload, and that many entries and a large body take no long time. All
//! in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, Preferences, RenderingContext, Servo, ServoBuilder, Sites, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(120);

/// The title says what is wrong, or `done` and whether the page has been here before.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><script>
const wrong = [];
const is = (what, found, wanted) => {
    found = JSON.stringify(found);
    wanted = JSON.stringify(wanted);
    if (found !== wanted) wrong.push(`${what}: ${found}, not ${wanted}`);
};
const fails = async (what, name, action) => {
    try { await action(); wrong.push(`${what}: did not fail`); }
    catch (error) { is(what, error.name, name); }
};
const paths = requests => requests.map(request => new URL(request.url).pathname + new URL(request.url).search);
const text = async response => response && await response.text();
(async () => {
    const before = await caches.has("kept");
    if (before) {
        is("kept", await text(await caches.match("/kept")), "kept text");
        is("names", await caches.keys(), ["kept"]);
    }
    const kept = await caches.open("kept");
    await kept.put("/kept", new Response("kept text", { headers: { "X-A": "b" }, status: 201 }));
    const found = await kept.match("/kept");
    is("status", [found.status, found.headers.get("x-a"), found.type], [201, "b", "default"]);

    const cache = await caches.open("one");
    is("no match", await cache.match("/a") === undefined, true);
    is("no match in any", await caches.match("/a") === undefined, true);
    is("put", await cache.put("/a?1", new Response("first")) === undefined, true);
    await cache.put("/a?2", new Response("second"));
    await cache.put("/a?1", new Response("third"));
    is("order", paths(await cache.keys()), ["/a?2", "/a?1"]);
    is("search", await text(await cache.match("/a?1")), "third");
    is("fragment", await text(await cache.match("/a?1#b")), "third");
    is("ignoreSearch", (await cache.matchAll("/a", { ignoreSearch: true })).length, 2);
    is("frozen", Object.isFrozen(await cache.matchAll()), true);
    is("method", await cache.match(new Request("/a?1", { method: "HEAD" })) === undefined, true);
    is("ignoreMethod", await text(await cache.match(new Request("/a?1", { method: "HEAD" }), { ignoreMethod: true })), "third");
    is("cacheName", await text(await caches.match("/a?1", { cacheName: "one" })), "third");
    is("other cacheName", await caches.match("/a?1", { cacheName: "kept" }) === undefined, true);
    is("delete", [await cache.delete("/a?1"), await cache.delete("/a?1")], [true, false]);

    await cache.put(new Request("/vary", { headers: { "X-V": "1" } }), new Response("v", { headers: { Vary: "X-V" } }));
    is("vary", await cache.match("/vary") === undefined, true);
    is("ignoreVary", await text(await cache.match("/vary", { ignoreVary: true })), "v");

    await fails("POST", "TypeError", () => cache.put(new Request("/a", { method: "POST" }), new Response("")));
    await fails("scheme", "TypeError", () => cache.put("data:,a", new Response("")));
    await fails("206", "TypeError", () => cache.put("/a", new Response("", { status: 206 })));
    await fails("Vary: *", "TypeError", () => cache.put("/a", new Response("", { headers: { Vary: "*" } })));
    const used = new Response("used");
    await used.text();
    await fails("used", "TypeError", () => cache.put("/a", used));
    const put = new Response("put");
    await cache.put("/a", put);
    is("used by put", put.bodyUsed, true);

    await cache.addAll(["/file/1", "/file/2"]);
    const file = await cache.match("/file/2");
    is("fetched", [file.type, new URL(file.url).pathname, await file.text()], ["basic", "/file/2", "file /file/2"]);
    await cache.add("/file/3");
    await fails("missing", "TypeError", () => cache.addAll(["/file/4", "/missing"]));
    is("nothing of it", await cache.match("/file/4") === undefined, true);
    await fails("twice", "InvalidStateError", () => cache.addAll(["/file/5", "/file/5"]));

    is("names", await caches.keys(), ["kept", "one"]);
    is("delete a cache", [await caches.delete("one"), await caches.delete("one"), await caches.has("one")], [true, false, false]);
    is("goes on", await text(await cache.match("/a")), "put");

    const start = performance.now();
    const many = await caches.open("many");
    for (let i = 0; i < 2000; i += 100)
        await Promise.all(Array.from({ length: 100 }, (_, j) => many.put(`/many/${i + j}`, new Response("x".repeat(100)))));
    is("many keys", (await many.keys()).length, 2000);
    const all = await many.matchAll();
    is("many responses", all.length, 2000);
    is("last", (await text(all[1999])).length, 100);
    console.log(`2000 entries: ${performance.now() - start} ms`);

    const next = performance.now();
    const bytes = new Uint8Array(50_000_000).fill(7);
    await many.put("/large", new Response(bytes));
    const large = new Uint8Array(await (await many.match("/large")).arrayBuffer());
    is("large", [large.length, large[0], large[49_999_999]], [50_000_000, 7, 7]);
    console.log(`50 MB: ${performance.now() - next} ms`);
    await caches.delete("many");
    document.title = wrong.length ? "wrong " + wrong.join("; ") : "done " + before;
})().catch(error => document.title = `wrong ${[...wrong, error + " " + error.stack].join("; ")}`);
</script>"#;

#[derive(Default)]
struct Page(RefCell<String>);

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.0.replace(title.unwrap_or_default());
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut first = String::new();
    for line in BufReader::new(stream.try_clone()?).lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if first.is_empty() {
            first = line;
        }
    }
    let path = first.split(' ').nth(1).unwrap_or_default();
    let (status, body) = match path {
        "/" => ("200 OK", PAGE.to_owned()),
        path if path.starts_with("/file/") => ("200 OK", format!("file {path}")),
        _ => ("404 Not Found", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Returns the title of the page, once it is finished.
fn wait(servo: &Servo, page: &Page) -> String {
    let start = Instant::now();
    loop {
        let title = page.0.borrow().clone();
        if title.starts_with("done") || title.starts_with("wrong") {
            println!("{title} after {:?}", start.elapsed());
            return page.0.take();
        }
        assert!(start.elapsed() < TIMEOUT, "the page did not finish");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn pages_can_use_caches() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(answer));
        }
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();

    let folder = std::env::temp_dir().join(format!("sanderling-caches-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let context = SoftwareRenderingContext::new(PhysicalSize::new(200, 200)).unwrap();
    let context: Rc<dyn RenderingContext> = Rc::new(context);
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            config_dir: Some(folder.clone()),
            ..Opts::default()
        })
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .url(url)
        .build();
    assert_eq!(wait(&servo, &page), "done false");
    webview.reload();
    assert_eq!(wait(&servo, &page), "done true");

    // While the page is open.
    assert!(servo.site_data_manager().forget(&Sites::All));
    webview.reload();
    assert_eq!(wait(&servo, &page), "done false");

    drop(webview);
    drop(servo);
    let _ = std::fs::remove_dir_all(folder);
}
