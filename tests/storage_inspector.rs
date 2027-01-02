//! Checks that the developer tools can read, change and delete what a page and its frames store, and
//! that looking at databases neither makes one nor gets in the page's way. All in one test, because a
//! process can have only one Servo.

#[allow(dead_code)]
#[path = "../src/inspect/mod.rs"]
mod inspect;

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use inspect::{Answer, Client, Inspector};
use serde_json::{Value, json};
use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    StringRequest, UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WorldDocumentId,
    WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);

const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><body><script>
const result = (request) => new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
});
const open = (version, change) => {
    const request = indexedDB.open("things", version);
    request.onupgradeneeded = () => change?.(request.result);
    return result(request);
};
let database;
(async () => {
    localStorage.a = "1";
    localStorage["{"] = '{"b":[1,2]}';
    sessionStorage.s = "2";
    document.cookie = "plain=3";
    database = await open(3, (database) => {
        database.createObjectStore("numbered", { keyPath: "id" }).createIndex("by name", "name");
        database.createObjectStore("free");
    });
    const change = database.transaction(["numbered", "free"], "readwrite");
    for (let id = 0; id < 250; id++) change.objectStore("numbered").put({ id, name: `n${id}` });
    const free = change.objectStore("free");
    const around = { when: new Date(0), none: undefined, big: 12n };
    around.itself = around;
    free.put(around, "a");
    free.put(new Map([["k", new Set([1])]]), new Date(5));
    free.put(new Uint8Array([1, 2]), [1, "x"]);
    free.put(new Blob(["abc"], { type: "text/plain" }), new Uint8Array([0, 200]));
    free.put("x".repeat(100000), 7);
    await new Promise((resolve) => change.oncomplete = resolve);
    const frame = document.createElement("iframe");
    frame.src = `http://127.0.0.1:${location.port}/frame`;
    await new Promise((resolve) => { frame.onload = resolve; document.body.append(frame); });
    document.title = "ready";
})().catch((error) => document.title = `failed: ${error}`);
</script>"#;

const FRAME: &str = "<!DOCTYPE html><script>localStorage.inside = 'frame'</script>";

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
    let (page, cookies) = match first.split(' ').nth(1) {
        Some("/") => (PAGE, "Set-Cookie: hidden=secret; HttpOnly; SameSite=Lax\r\n"),
        Some("/frame") => {
            (FRAME, "Set-Cookie: part=4; Secure; HttpOnly; SameSite=None; Partitioned\r\n")
        }
        _ => ("", ""),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n{cookies}Content-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

struct Page {
    inspector: Inspector,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        self.inspector.handle(&webview, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.inspector.document_closed(document);
    }
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
    view: WebView,
}

impl Browser {
    #[track_caller]
    fn wait<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(result) = done() {
                return result;
            }
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[track_caller]
    fn ask(&self, method: &str, params: Value) -> Answer {
        let answer = Rc::new(RefCell::new(None));
        let answered = answer.clone();
        self.page.inspector.call(self.view.id(), method, params, move |it| {
            answered.replace(Some(it));
        });
        self.wait(method, || answer.take())
    }

    #[track_caller]
    fn get(&self, method: &str, params: Value) -> Value {
        self.ask(method, params).unwrap_or_else(|error| panic!("{method}: {}", error.message))
    }

    /// What the page itself says. A promise is waited for.
    #[track_caller]
    fn run(&self, script: &str) -> String {
        let run = |script: &str| {
            let answer = Rc::new(RefCell::new(None));
            let answered = answer.clone();
            self.view.evaluate_javascript(script, move |it| drop(answered.replace(Some(it))));
            self.wait(script, || answer.take()).unwrap_or_else(|error| panic!("{script}: {error:?}"))
        };
        run(&format!(
            "window.answer = undefined; (async () => String(await ({script})))()
                .catch((error) => `failed: ${{error}}`).then((text) => window.answer = text); 0"
        ));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let JSValue::String(text) = run("window.answer") {
                return text;
            }
            assert!(Instant::now() < deadline, "no answer: {script}");
        }
    }
}

fn named<'a>(cookies: &'a Value, name: &str) -> Option<&'a Value> {
    cookies["cookies"].as_array().unwrap().iter().find(|cookie| cookie["name"] == name)
}

#[test]
fn looks_into_storage() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(answer));
        }
    });
    let address = format!("http://localhost:{port}/");
    let folder = std::env::temp_dir().join(format!("sanderling-looking-{}", std::process::id()));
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
            dom_indexeddb_enabled: true,
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let content = Rc::new(UserContentManager::new(&servo));
    let page = Rc::new(Page { inspector: Inspector::new(content.clone()) });
    let view = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .user_content_manager(content)
        .url(Url::parse(&address).unwrap())
        .build();
    let browser = Browser { servo, page, view };
    let title = browser.wait("the page", || {
        browser.view.page_title().filter(|title| title != "loading" && !title.is_empty())
    });
    assert_eq!(title, "ready");
    let client = browser.page.inspector.watch(&browser.view);
    // The scripts start in the page and in the frame.
    browser.get("DOMStorage.disable", json!({}));
    browser.wait("the frame", || {
        (browser.page.inspector.frames(browser.view.id()).len() == 2).then_some(())
    });

    web_storage(&browser, &client, port);
    databases(&browser);
    cookies(&browser, &address);
    let caches = || browser.get("CacheStorage.requestCacheNames", json!({}))["caches"].clone();
    assert_eq!(caches(), json!([]));
    assert_eq!(browser.run("caches.open('kept').then(() => 'made')"), "made");
    assert_eq!(caches()[0]["cacheName"], "kept");

    drop((client, browser));
    let _ = std::fs::remove_dir_all(folder);
}

fn web_storage(browser: &Browser, client: &Client, port: u16) {
    let local = json!({ "isLocalStorage": true });
    let session = json!({ "isLocalStorage": false });
    let items = |id: &Value| {
        let answer = browser.get("DOMStorage.getDOMStorageItems", json!({ "storageId": id }));
        answer["entries"].clone()
    };
    assert_eq!(items(&local), json!([["a", "1"], ["{", r#"{"b":[1,2]}"#]]));
    assert_eq!(items(&session), json!([["s", "2"]]));
    let inside = json!({
        "isLocalStorage": true, "securityOrigin": format!("http://127.0.0.1:{port}"),
    });
    assert_eq!(items(&inside), json!([["inside", "frame"]]));
    let foreign = json!({ "isLocalStorage": true, "securityOrigin": "http://other.test" });
    let foreign = json!({ "storageId": foreign });
    assert!(browser.ask("DOMStorage.getDOMStorageItems", foreign).is_err());

    // Changes of the page are told, though it gets no `storage` event for them itself.
    browser.get("DOMStorage.enable", json!({}));
    client.take_events();
    browser.run("localStorage.a = 'changed', localStorage.removeItem('{'), sessionStorage.t = 'new'");
    let mut told = Vec::new();
    browser.wait("the changes", || {
        let events = client.take_events().into_iter();
        told.extend(events.filter(|event| event.method.starts_with("DOMStorage.")));
        (told.len() >= 3).then_some(())
    });
    let find = |method: &str| {
        let event = told.iter().find(|event| event.method == format!("DOMStorage.{method}"));
        event.unwrap_or_else(|| panic!("{method}: {told:?}")).params.clone()
    };
    let updated = find("domStorageItemUpdated");
    assert_eq!((&updated["oldValue"], &updated["newValue"]), (&json!("1"), &json!("changed")));
    assert_eq!(find("domStorageItemRemoved")["key"], "{");
    assert_eq!(find("domStorageItemAdded")["storageId"]["isLocalStorage"], false);
    browser.get("DOMStorage.disable", json!({}));

    let set = json!({ "storageId": local, "key": "ours", "value": "é\n" });
    browser.get("DOMStorage.setDOMStorageItem", set);
    assert_eq!(browser.run("localStorage.ours"), "é\n");
    browser.get("DOMStorage.removeDOMStorageItem", json!({ "storageId": local, "key": "a" }));
    assert_eq!(browser.run("Object.keys(localStorage)"), "ours");
    browser.get("DOMStorage.clear", json!({ "storageId": session }));
    assert_eq!(browser.run("sessionStorage.length + ' ' + localStorage.length"), "0 1");
}

fn databases(browser: &Browser) {
    let names = || browser.get("IndexedDB.requestDatabaseNames", json!({}))["databaseNames"].clone();
    let known = "indexedDB.databases().then((all) => all.map((it) => it.name + it.version))";
    assert_eq!(names(), json!(["things"]));

    // Looking for what is not there.
    let none = json!({ "databaseName": "none", "objectStoreName": "s" });
    for method in ["requestDatabase", "requestData", "getMetadata", "clearObjectStore", "deleteDatabase"] {
        assert!(browser.ask(&format!("IndexedDB.{method}"), none.clone()).is_err(), "{method}");
    }
    assert_eq!(browser.run(known), "things3");

    let answer = browser.get("IndexedDB.requestDatabase", json!({ "databaseName": "things" }));
    let found = &answer["databaseWithObjectStores"];
    assert_eq!(found["version"], 3);
    let stores = found["objectStores"].as_array().unwrap();
    assert_eq!(stores.len(), 2);
    assert_eq!(stores[1]["name"], "numbered");
    assert_eq!(stores[1]["keyPath"], json!({ "type": "string", "string": "id" }));
    assert_eq!(stores[1]["indexes"][0]["name"], "by name");

    let ask = |store: &str, method: &str, more: Value| {
        let mut params = json!({ "databaseName": "things", "objectStoreName": store });
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        browser.get(&format!("IndexedDB.{method}"), params)
    };
    let count = |store: &str| ask(store, "getMetadata", json!({}))["entriesCount"].clone();
    assert_eq!(count("numbered"), 250);
    let first = ask("numbered", "requestData", json!({ "pageSize": 200 }));
    let entries = first["objectStoreDataEntries"].as_array().unwrap();
    assert_eq!((entries.len(), &first["hasMore"]), (200, &json!(true)));
    let after = json!({ "lower": entries[199]["encodedKey"], "lowerOpen": true });
    let rest = ask("numbered", "requestData", json!({ "pageSize": 200, "keyRange": after }));
    let entries = rest["objectStoreDataEntries"].as_array().unwrap();
    assert_eq!((entries.len(), &rest["hasMore"]), (50, &json!(false)));
    assert_eq!(entries[0]["value"]["description"], r#"{id: 200, name: "n200"}"#);

    // All kinds of keys and values.
    let free = ask("free", "requestData", json!({}));
    let entries = free["objectStoreDataEntries"].as_array().unwrap();
    let text = |index: usize, part: &str| entries[index][part]["description"].as_str().unwrap();
    assert_eq!(entries.len(), 5);
    let long = &entries[0]["value"];
    assert!(long["isCut"] == true && long["description"].as_str().unwrap().len() < 1000);
    assert_eq!(text(1, "primaryKey"), "Date(1970-01-01T00:00:00.005Z)");
    assert_eq!(text(1, "value"), r#"Map(1) {"k" => Set(1) {1}}"#);
    assert_eq!(
        text(2, "value"),
        "{when: Date(1970-01-01T00:00:00.000Z), none: undefined, big: 12n, itself: <circular>}",
    );
    assert_eq!(text(3, "primaryKey"), "Binary(00c8)");
    assert_eq!(text(3, "value"), r#"Blob("text/plain", 3 bytes)"#);
    assert_eq!(text(4, "value"), "Uint8Array(2) [1, 2]");
    let whole = json!({ "lower": { "type": "number", "number": 7 }, "upper": { "type": "number", "number": 7 } });
    let whole = ask("free", "requestData", json!({ "keyRange": whole, "valueSize": 200_000 }));
    let whole = &whole["objectStoreDataEntries"][0]["value"];
    assert_eq!(whole["value"].as_str().unwrap().len(), 100_000);

    for (left, entry) in entries.iter().enumerate().rev() {
        let key = &entry["encodedKey"];
        let range = json!({ "keyRange": { "lower": key, "upper": key } });
        ask("free", "deleteObjectStoreEntries", range);
        assert_eq!(count("free"), left, "{key}");
    }
    let without_range = json!({ "databaseName": "things", "objectStoreName": "numbered" });
    assert!(browser.ask("IndexedDB.deleteObjectStoreEntries", without_range).is_err());
    ask("numbered", "clearObjectStore", json!({}));
    assert_eq!(count("numbered"), 0);

    // None of this keeps the page from another version, not even while a question is on its way.
    let looking = json!({ "databaseName": "things", "objectStoreName": "numbered" });
    let tab = browser.view.id();
    browser.page.inspector.call(tab, "IndexedDB.requestData", looking, |_| {});
    let change = "(database.close(), open(4, (it) => it.createObjectStore('more'))
        .then((it) => (database = it).version))";
    assert_eq!(browser.run(change), "4");
    assert_eq!(browser.run(known), "things4");

    // The page still holds it, so it goes once that ends.
    let things = json!({ "databaseName": "things" });
    let error = browser.ask("IndexedDB.deleteDatabase", things).unwrap_err();
    assert!(error.message.contains("still uses"), "{}", error.message);
    browser.run("database.close()");
    browser.wait("the deletion", || (names() == json!([])).then_some(()));
    browser.run("open(1).then((it) => it.close())");
    browser.get("IndexedDB.deleteDatabase", json!({ "databaseName": "things" }));
    assert_eq!(names(), json!([]));
}

fn cookies(browser: &Browser, address: &str) {
    let all = || browser.get("Network.getCookies", json!({}));
    let cookies = all();
    let hidden = named(&cookies, "hidden").expect("the cookie with HttpOnly");
    assert_eq!((&hidden["value"], &hidden["httpOnly"]), (&json!("secret"), &json!(true)));
    assert_eq!((&hidden["sameSite"], &hidden["session"]), (&json!("Lax"), &json!(true)));
    let part = named(&cookies, "part").expect("the cookie of the frame");
    assert_eq!(part["domain"], "127.0.0.1");
    assert_eq!(part["partitionKey"]["topLevelSite"], "http://localhost");
    let own = browser.get("Network.getCookies", json!({ "urls": [address] }));
    assert!(named(&own, "part").is_none() && named(&own, "plain").is_some());
    let stored = browser.get("Storage.getCookies", json!({}));
    assert_eq!(stored["cookies"].as_array().unwrap().len(), 3);

    let set = |more: Value| {
        let mut params = json!({ "url": address, "path": "/" });
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        browser.ask("Network.setCookie", params)
    };
    set(json!({ "name": "plain", "value": "changed", "expires": 4e9 })).unwrap();
    assert_eq!(browser.run("document.cookie"), "plain=changed");
    assert_eq!(named(&all(), "plain").unwrap()["session"], false);
    set(json!({ "name": "hidden", "value": "ours", "httpOnly": true })).unwrap();
    assert_eq!(browser.run("document.cookie"), "plain=changed");
    // The same is refused as from a server.
    for refused in [
        json!({ "name": "x", "value": "secret; Domain=other.test" }),
        json!({ "name": "x", "value": "secret", "sameSite": "None" }),
        json!({ "name": "x", "value": "secret", "domain": "other.test" }),
        json!({ "name": "__Secure-x", "value": "secret" }),
        json!({ "name": "x", "value": "secret".repeat(1000) }),
    ] {
        let error = set(refused.clone()).expect_err(&refused.to_string());
        assert!(!error.message.contains("secret"), "{}", error.message);
    }

    // Only the one that is meant goes.
    let delete = |params: Value| browser.get("Network.deleteCookies", params);
    delete(json!({ "name": "part", "domain": "127.0.0.1" }));
    assert!(named(&all(), "part").is_some());
    delete(json!({ "name": "part", "domain": "127.0.0.1", "partitionKey": part["partitionKey"] }));
    assert!(named(&all(), "part").is_none());
    delete(json!({ "name": "hidden", "url": address }));
    delete(json!({ "name": "plain", "domain": "localhost", "path": "/other" }));
    assert_eq!(all()["cookies"].as_array().unwrap().len(), 1);
    delete(json!({ "name": "plain", "domain": "localhost", "path": "/" }));
    assert_eq!(browser.run("document.cookie"), "");
}
