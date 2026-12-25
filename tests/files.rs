//! Checks that web pages cannot reach the files on this computer, and that the user still can. All
//! in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(10);
const PICTURE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#;

/// Tries to use the folder in place of `FOLDER`, and says in its title what worked. The frame has a
/// second to answer.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><script>
const worked = [];
const attempt = (name, element, address) => new Promise(done => {
    element.onload = () => { worked.push(name); done(); };
    element.onerror = done;
    element.src = "FOLDER" + address;
    document.head.append(element);
});
addEventListener("message", ({ data }) => worked.push(data));
addEventListener("load", async () => {
    const frame = document.createElement("iframe");
    frame.src = "FOLDER" + "frame.html";
    document.body.append(frame);
    await attempt("picture", new Image(), "picture.svg");
    await attempt("script", document.createElement("script"), "script.js");
    await fetch("FOLDER" + "script.js").then(() => worked.push("fetch"), () => {});
    setTimeout(() => document.title = "worked: " + worked.sort(), 1000);
});
</script><body>"#;

#[derive(Default)]
struct Page {
    titles: RefCell<Vec<String>>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.titles.borrow_mut().extend(title);
    }
}

fn serve(page: String) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser closes the connection early.
            let _ = answer(stream.unwrap(), &page);
        }
    });
    Url::parse(&url).unwrap()
}

/// `/sent-on` is a redirect to a file.
fn answer(mut stream: TcpStream, page: &str) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let is_sent_on = first.contains("/sent-on");
    let (status, page) = if is_sent_on { ("302 Found", "") } else { ("200 OK", page) };
    let folder = page_folder();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nLocation: {folder}frame.html\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

fn page_folder() -> Url {
    let folder = std::env::temp_dir().join(format!("sanderling-files-{}", std::process::id()));
    Url::from_directory_path(folder).unwrap()
}

fn wait_for(servo: &Servo, page: &Page, title: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while page.titles.borrow().last().is_none_or(|last| last != title) {
        assert!(Instant::now() < deadline, "{title}: {:?}", page.titles);
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

fn wait_a_little(servo: &Servo) {
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn only_the_user_opens_files() {
    let folder = page_folder();
    let path = folder.to_file_path().unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let write = |name: &str, text: &str| std::fs::write(path.join(name), text).unwrap();
    write("picture.svg", PICTURE);
    write("script.js", "");
    write(
        "frame.html",
        "<title>a file</title><script>parent.postMessage('frame', '*')</script>",
    );
    let page_with_attempts = PAGE.replace("FOLDER", folder.as_str());
    write("page.html", &page_with_attempts);
    let site = serve(page_with_attempts);

    let rendering_context =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(500, 500)).unwrap());
    rendering_context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, rendering_context)
        .delegate(page.clone())
        .url(site.clone())
        .build();

    // Nothing works for a web page.
    wait_for(&servo, &page, "worked:");
    for script in [
        format!("location = '{folder}frame.html'"),
        "location = '/sent-on'".to_owned(),
    ] {
        webview.evaluate_javascript(script, |_| {});
        wait_a_little(&servo);
        assert!(!page.titles.borrow().iter().any(|title| title == "a file"));
        webview.load(site.clone());
        wait_for(&servo, &page, "worked:");
    }

    // A file that the user opens can use others, as in other browsers.
    webview.load(folder.join("page.html").unwrap());
    wait_for(&servo, &page, "worked: frame,picture,script");
    webview.load(folder.join("frame.html").unwrap());
    wait_for(&servo, &page, "a file");
    std::fs::remove_dir_all(path).unwrap();
}
