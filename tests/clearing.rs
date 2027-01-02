//! Checks that what sites have stored is listed, and that deleting it leaves nothing of the site
//! that was meant and everything of the others. All in one test, because a process can have only one
//! Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, Preferences, RenderingContext, Servo, ServoBuilder, Sites, SoftwareRenderingContext,
    StoredSite, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Says what it finds, then stores something in every way. The database stays open.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><script>
const wait = request => new Promise((done, fail) => {
    request.onsuccess = () => done(request.result);
    request.onerror = () => fail(request.error);
});
(async () => {
    const found = [];
    if (document.cookie) found.push("cookie");
    if (localStorage.a) found.push("local");
    if (sessionStorage.a) found.push("session");
    const opening = indexedDB.open("a", 1);
    opening.onupgradeneeded = () => opening.result.createObjectStore("s");
    const database = await wait(opening);
    if (await wait(database.transaction("s").objectStore("s").get(1))) found.push("database");
    document.cookie = "a=1; max-age=1000";
    localStorage.a = sessionStorage.a = "1";
    const change = database.transaction("s", "readwrite");
    change.objectStore("s").put("x".repeat(100000), 1);
    await new Promise(done => change.oncomplete = done);
    document.title = "found " + found.join(" ");
})().catch(error => document.title = "found " + error);
</script>"#;

/// Says at once what it finds. Its answer asks to clear the storage.
const LEAVING: &str = r#"<!DOCTYPE html><title>loading</title><script>
document.title = "found" + (localStorage.a ? " local" : "") + (sessionStorage.a ? " session" : "");
</script>"#;

/// Whether the page `LEAVING` was asked for.
static IS_LEAVING: AtomicBool = AtomicBool::new(false);

const ALL: &str = "found cookie local session database";
const NOTHING: &str = "found";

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
    let mut is_leaving = false;
    for line in BufReader::new(stream.try_clone()?).lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        is_leaving |= line.starts_with("GET /leave ");
    }
    let (page, header) = if is_leaving {
        (LEAVING, "Clear-Site-Data: \"storage\"\r\n")
    } else {
        (PAGE, "")
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n{header}Content-Length: {}\r\n\r\n{page}",
        page.len()
    )?;
    IS_LEAVING.fetch_or(is_leaving, Ordering::SeqCst);
    Ok(())
}

/// Returns what the page has found, once it is done.
fn wait(servo: &Servo, page: &Page) -> String {
    let start = Instant::now();
    while !page.0.borrow().starts_with("found") {
        assert!(start.elapsed() < TIMEOUT, "the page did not finish");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
    page.0.take()
}

/// The sites, and whether each has cookies, other data, and databases.
fn stored(servo: &Servo) -> Vec<(String, bool, bool, bool)> {
    let sites = servo.site_data_manager().stored_sites().into_iter();
    let row = |site: StoredSite| (site.name, site.cookies > 0, site.has_data, site.bytes > 0);
    sites.map(row).collect()
}

#[test]
fn forgets_what_is_meant() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(answer));
        }
    });
    let one = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let other = Url::parse(&format!("http://localhost:{port}/")).unwrap();

    let folder = std::env::temp_dir().join(format!("sanderling-clearing-{}", std::process::id()));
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
    let open = |url: &Url| {
        let page = Rc::new(Page::default());
        let webview = WebViewBuilder::new(&servo, context.clone())
            .delegate(page.clone())
            .url(url.clone())
            .build();
        (webview, page)
    };
    let ((first, first_page), (second, second_page)) = (open(&one), open(&other));
    assert_eq!(wait(&servo, &first_page), NOTHING);
    assert_eq!(wait(&servo, &second_page), NOTHING);
    let load = |webview: &WebView, page: &Page| {
        page.0.take();
        webview.reload();
        wait(&servo, page)
    };
    let load_one = || load(&first, &first_page);
    let load_other = || load(&second, &second_page);
    let all = |name: &str| (name.to_owned(), true, true, true);

    assert_eq!([load_one(), load_other()], [ALL, ALL]);
    assert_eq!(stored(&servo), [all("127.0.0.1"), all("localhost")]);

    // While the page is open and holds its database.
    let named = Sites::Named(vec!["127.0.0.1".into()]);
    assert!(servo.site_data_manager().forget(&named));
    assert_eq!(stored(&servo), [all("localhost")]);
    assert_eq!([load_one(), load_other()], [NOTHING, ALL]);
    assert_eq!(load_one(), ALL);

    assert!(servo.site_data_manager().forget(&Sites::All));
    assert_eq!(stored(&servo), []);
    let left = std::fs::read(folder.join("cookie_jar.json")).unwrap_or_default();
    assert!(!String::from_utf8_lossy(&left).contains("127.0.0.1"));
    assert_eq!([load_one(), load_other()], [NOTHING, NOTHING]);

    // A page that clears its storage with `Clear-Site-Data` never finds it, also when the browser
    // is busy just then.
    first_page.0.take();
    first.load(one.join("leave").unwrap());
    let start = Instant::now();
    while !IS_LEAVING.load(Ordering::SeqCst) {
        assert!(start.elapsed() < TIMEOUT, "the page was not asked for");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_secs(1));
    assert_eq!(wait(&servo, &first_page), NOTHING);
    assert_eq!(load_other(), ALL);

    drop((first, second));
    drop(servo);
    let _ = std::fs::remove_dir_all(folder);
}
