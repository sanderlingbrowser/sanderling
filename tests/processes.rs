//! Checks pages that run in processes of their own. All in one test, because a process can have
//! only one Servo.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, LoadStatus, Opts, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Says in its title whether it can show a file of this computer.
const PAGE: &str = r#"<!DOCTYPE html><script>
    const image = new Image();
    image.onload = () => document.title = "the file is there";
    image.onerror = () => document.title = "no file";
    image.src = "FILE";
</script>"#;

/// Puts what it knows of itself and of how it was loaded into its title.
const REPORT: &str = r#"<!DOCTYPE html><script>
    const old = [document.cookie, localStorage.getItem("name")];
    // Frames of other sites may set only such cookies.
    document.cookie = `name=${location.hostname}; SameSite=None; Secure`;
    localStorage.setItem("name", location.hostname);
    const text = [
        location.hostname, "REQUEST", "from " + document.referrer, "had " + old,
        "has " + [document.cookie, localStorage.getItem("name")]
    ].join("; ");
    if (parent !== window) {
        // These have the origin of the page around them.
        const frame = document.createElement("iframe");
        frame.srcdoc = `<script>top.postMessage("in it: " + localStorage.getItem("name"), "*")<\/script>`;
        document.documentElement.append(frame);
        const blank = document.createElement("iframe");
        document.documentElement.append(blank);
        blank.contentWindow.eval(`top.postMessage("blank: " + localStorage.getItem("name"), "*")`);
        onmessage = event => location.href = event.data;
        top.postMessage(text, "*");
    } else
        document.title = text;
</script>"#;

/// Collects what its frame says.
const FRAME: &str = r#"<!DOCTYPE html><script>
    const texts = [];
    onmessage = event => {
        texts.push(new URL(event.origin).hostname + " says " + event.data);
        document.title = texts.sort().join(" | ");
    };
    let loads = 0;
</script><iframe src="ADDRESS" onload="loads++"></iframe>"#;

/// Answers according to the path:
///
/// - `/307/ADDRESS` and the like redirect to the address.
/// - `/loop/PORT` redirects to the same path at another site.
/// - `/frame/ADDRESS` shows the address in a frame.
/// - Everything else is a page that says how it was loaded.
fn serve_sites() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let loops = Arc::new(AtomicUsize::new(0));
    let count = loops.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let count = count.clone();
            thread::spawn(move || answer_for_site(stream.unwrap(), &count));
        }
    });
    (port, loops)
}

fn answer_for_site(mut stream: TcpStream, loops: &AtomicUsize) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line.trim().is_empty() {
            break;
        }
        lines.push(line.trim().to_owned());
    }
    let header = |name: &str| {
        lines.iter().skip(1).find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then_some(value)
        })
    };
    let length = header("Content-Length").map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let mut request = lines.first().map_or("", |line| line).split(' ');
    let method = request.next().unwrap_or_default();
    let path = request.next().unwrap_or_default().trim_start_matches('/');
    let (first, rest) = path.split_once('/').unwrap_or((path, ""));
    let redirect = |status: &str, to: &str| {
        format!(
            "HTTP/1.1 {status} Redirect\r\nConnection: close\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n"
        )
    };
    let page = |page: &str| {
        format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nReferrer-Policy: unsafe-url\r\nContent-Length: {}\r\n\r\n{page}",
            page.len()
        )
    };
    let answer = match first {
        "301" | "302" | "303" | "307" => redirect(first, rest),
        "loop" => {
            loops.fetch_add(1, Ordering::Relaxed);
            // Not localhost, which Windows first looks for at another address, for a long time.
            let is_second = header("Host").is_some_and(|host| host.starts_with("127.0.0.2"));
            let next = if is_second { "127.0.0.1" } else { "127.0.0.2" };
            redirect("302", &format!("http://{next}:{rest}/loop/{rest}"))
        }
        "frame" => page(&FRAME.replace("ADDRESS", rest)),
        _ => {
            let site = header("Sec-Fetch-Site").unwrap_or_default();
            let body = String::from_utf8_lossy(&body);
            // Titles have no double spaces.
            let request = format!("{method} {body} {site}").replace("  ", " ");
            page(&REPORT.replace("REQUEST", &request))
        }
    };
    stream.write_all(answer.as_bytes())
}

/// Each site has a process and data of its own, also when a redirect leads from one to another.
fn check_sites(servo: &Servo, open: impl Fn(Url) -> (WebView, Rc<Page>)) {
    let (port, loops) = serve_sites();
    let at = |host: &str, path: &str| format!("http://{host}:{port}/{path}");
    let run = |view: &WebView, script: &str| {
        let answer = Rc::new(RefCell::new(None));
        let result = answer.clone();
        view.evaluate_javascript(script, move |value| {
            *result.borrow_mut() = Some(value);
        });
        wait_until(servo, script, || answer.borrow().is_some());
        answer.take().unwrap().unwrap()
    };
    let wait_for = |page: &Page, title: &str| {
        let deadline = Instant::now() + TIMEOUT;
        while *page.title.borrow() != title {
            let now = page.title.borrow().clone();
            assert!(Instant::now() < deadline, "{title:?} expected, but {now:?}");
            servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    };

    // From the browser's address field, over two sites.
    let last = at("localhost", "page");
    let first = at(
        "127.0.0.1",
        &format!("302/{}", at("127.0.0.2", &format!("302/{last}"))),
    );
    let (view, page) = open(Url::parse(&first).unwrap());
    let title = "localhost; GET none; from ; had ,; has name=localhost,localhost";
    wait_for(&page, title);
    // Until then, going elsewhere replaces the page.
    let wait_for_load = || {
        wait_until(servo, "the whole page", || {
            view.load_status() == LoadStatus::Complete
        });
    };
    wait_for_load();
    assert_eq!(view.url().unwrap().as_str(), last);
    assert!(!view.can_go_back());

    // From a page. The page that redirects is not in the history.
    let title = |request: &str, had: &str| {
        let from = at("localhost", "page");
        format!("127.0.0.2; {request}; from {from}; had {had}; has name=127.0.0.2,127.0.0.2")
    };
    let to = at("127.0.0.1", &format!("302/{}", at("127.0.0.2", "a")));
    run(&view, &format!("void (location.href = '{to}')"));
    wait_for(&page, &title("GET cross-site", ","));
    // The page can say its title before the browser has it in the history.
    let wait_for_address = || {
        wait_until(servo, "the new address", || {
            view.url().is_some_and(|url| url.as_str() != last)
        });
    };
    wait_for_address();
    assert_eq!(run(&view, "history.length"), JSValue::Number(2.0));
    view.go_back(1);
    wait_until(servo, "the page before", || {
        view.url().is_some_and(|url| url.as_str() == last)
    });
    assert!(view.can_go_forward());
    wait_for_load();

    // Forms keep what they send with some redirects.
    for (status, request) in [("307", "POST a=b cross-site"), ("302", "GET cross-site")] {
        let to = at(
            "127.0.0.1",
            &format!("{status}/{}", at("127.0.0.2", "sent")),
        );
        run(
            &view,
            &format!(
                "document.documentElement.insertAdjacentHTML('beforeend',
                    `<form method=post action='{to}'><input name=a value=b></form>`);
                [...document.forms].pop().submit()"
            ),
        );
        wait_for(&page, &title(request, "name=127.0.0.2,127.0.0.2"));
        wait_for_address();
        view.go_back(1);
        wait_until(servo, "the page before", || {
            view.url().is_some_and(|url| url.as_str() == last)
        });
        wait_for_load();
    }

    // In a frame, which then goes elsewhere by itself.
    let inner = at("localhost", "inner");
    let redirect = at("127.0.0.1", &format!("302/{inner}"));
    let outer = at("127.0.0.1", &format!("frame/{redirect}"));
    let (view, page) = open(Url::parse(&outer).unwrap());
    let localhost = format!(
        "localhost says blank: localhost | localhost says in it: localhost | localhost says localhost; GET cross-site; from {outer}; had name=localhost,localhost; has name=localhost,localhost"
    );
    wait_for(&page, &localhost);
    wait_until(servo, "the frame", || {
        run(&view, "loads") == JSValue::Number(1.0)
    });
    assert_eq!(run(&view, "history.length"), JSValue::Number(1.0));

    let to = at("127.0.0.1", &format!("302/{}", at("127.0.0.2", "inner")));
    run(
        &view,
        &format!("texts.length = 0; frames[0].postMessage('{to}', '*')"),
    );
    let elsewhere = format!(
        "127.0.0.2 says 127.0.0.2; GET cross-site; from {inner}; had name=127.0.0.2,127.0.0.2; has name=127.0.0.2,127.0.0.2 | 127.0.0.2 says blank: 127.0.0.2 | 127.0.0.2 says in it: 127.0.0.2"
    );
    wait_for(&page, &elsewhere);

    // Addresses that lead nowhere end at some time.
    let endless = at("127.0.0.1", &format!("loop/{port}"));
    let (view, _page) = open(Url::parse(&endless).unwrap());
    wait_until(servo, "the end of the redirects", || {
        view.load_status() == LoadStatus::Complete
    });
    assert_eq!(loops.load(Ordering::Relaxed), 21);
}

#[derive(Default)]
struct Page {
    title: RefCell<String>,
    has_crashed: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        *self.title.borrow_mut() = title.unwrap_or_default();
    }

    fn notify_crashed(&self, _: WebView, _: String, _: Option<String>) {
        self.has_crashed.set(true);
    }
}

fn serve(page: String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = answer(stream.unwrap(), &page);
        }
    });
    port
}

fn answer(mut stream: TcpStream, page: &str) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
    let length = page.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {length}\r\n\r\n{page}"
    )
}

fn wait_until(servo: &Servo, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

/// There is also one that talks to servers.
fn is_for_pages(process: &str) -> bool {
    let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
    String::from_utf8_lossy(&arguments).contains("--content-process")
}

/// The processes that this one has started, the oldest first.
#[cfg(target_os = "linux")]
fn page_processes() -> Vec<String> {
    let mut processes: Vec<String> = fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .flat_map(|children| {
            children
                .split_whitespace()
                .filter(|process| is_for_pages(process))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    // Not by their numbers, which start again at some time.
    processes.sort_by_key(|process| {
        let state = fs::read_to_string(format!("/proc/{process}/stat")).unwrap_or_default();
        let after_name = state.rsplit(')').next().unwrap_or_default().to_owned();
        let started = after_name.split_whitespace().nth(19).map(str::to_owned);
        started.and_then(|started| started.parse::<u64>().ok())
    });
    processes
}

#[test]
fn pages_have_their_own_processes() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    let folder = std::env::temp_dir().join(format!("sanderling-processes-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let picture = folder.join("picture.svg");
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"/>"#;
    fs::write(&picture, svg).unwrap();
    let page = PAGE.replace("FILE", Url::from_file_path(&picture).unwrap().as_str());
    let file = folder.join("page.html");
    fs::write(&file, &page).unwrap();
    let port = serve(page);

    // As in the browser.
    servo::KEEPS_SPARE_PROCESS.store(true, Ordering::Relaxed);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            // Otherwise the browser ends with the first page that crashes.
            hard_fail: false,
            ..Opts::default()
        })
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let open = |url: Url| {
        let page = Rc::new(Page::default());
        let view = WebViewBuilder::new(&servo, context.clone())
            .delegate(page.clone())
            .url(url)
            .build();
        (view, page)
    };

    // A process waits for the first site.
    #[cfg(target_os = "linux")]
    let waiting = {
        wait_until(&servo, "a process that waits", || {
            page_processes().len() == 1
        });
        page_processes()
    };

    // Web pages cannot show files, and find out as usual. Files can.
    let (_first_view, first) = open(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap());
    wait_until(&servo, "a web page", || *first.title.borrow() == "no file");
    let (second_view, second) = open(Url::parse(&format!("http://localhost:{port}/")).unwrap());
    wait_until(&servo, "another site", || {
        *second.title.borrow() == "no file"
    });
    #[cfg(target_os = "linux")]
    wait_until(&servo, "another one that waits", || {
        page_processes().len() == 3
    });
    let (_third_view, third) = open(Url::from_file_path(&file).unwrap());
    wait_until(&servo, "a file", || {
        *third.title.borrow() == "the file is there"
    });

    // When a process crashes, only its pages are gone.
    #[cfg(target_os = "linux")]
    {
        // One for each page, and one that waits for the next site.
        wait_until(&servo, "all processes", || page_processes().len() == 4);
        let processes = page_processes();
        assert_eq!(processes[0], waiting[0], "{processes:?}");
        let end = |process: &str| {
            let killed = std::process::Command::new("kill")
                .args(["-9", process])
                .status();
            assert!(killed.unwrap().success());
        };
        end(&processes[0]);
        wait_until(&servo, "the news of the crash", || first.has_crashed.get());

        // Nothing depends on the one that waits.
        end(&processes[2]);
        wait_until(&servo, "the end of both", || page_processes().len() == 2);
    }
    let answer = Rc::new(RefCell::new(None));
    let result = answer.clone();
    second_view.evaluate_javascript("6 * 7", move |value| {
        *result.borrow_mut() = value.ok();
    });
    wait_until(&servo, "the other page", || answer.borrow().is_some());
    assert_eq!(*answer.borrow(), Some(JSValue::Number(42.0)));
    assert!(!second.has_crashed.get() && !third.has_crashed.get());

    check_sites(&servo, open);

    let _ = fs::remove_dir_all(folder);
}
