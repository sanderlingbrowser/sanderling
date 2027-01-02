//! Checks that the process of a closed page ends, also while a script there never does, and that
//! those which something still needs stay. On Linux only, where counting them is easy.

#![cfg(target_os = "linux")]

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    CreateNewWebViewRequest, Opts, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Longer than a process may take to end.
const LONG: Duration = Duration::from_secs(8);

const STUCK: &str = "<!DOCTYPE html><title>stuck</title><script>
    setTimeout(() => { for (;;); }, 200);
</script>";

/// Its frame of another site gets stuck, and is taken out then.
const FRAME: &str = "<!DOCTYPE html><title>frame</title><script>
    const frame = document.createElement('iframe');
    frame.src = `http://localhost:${location.port}/stuck`;
    frame.onload = () => setTimeout(() => { frame.remove(); document.title = 'removed'; }, 1000);
    document.documentElement.append(frame);
</script>";

const OPENER: &str = "<!DOCTYPE html><title>opener</title><script>window.open('/calm')</script>";

const CALM: &str = "<!DOCTYPE html><title>calm</title><script>
    addEventListener('pageshow', event => { if (event.persisted) document.title = 'back'; });
</script>";

fn serve() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines
                .next()
                .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
            {}
            let page = match first.split(' ').nth(1) {
                Some("/stuck") => STUCK,
                Some("/frame") => FRAME,
                Some("/opener") => OPENER,
                _ => CALM,
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: {}\r\n\r\n{page}",
                page.len()
            );
        }
    });
    port
}

fn is_for_pages(process: &str) -> bool {
    let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
    String::from_utf8_lossy(&arguments).contains("--content-process")
}

fn count_processes() -> usize {
    let threads = fs::read_dir("/proc/self/task").unwrap();
    threads
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .map(|children| {
            children
                .split_whitespace()
                .filter(|one| is_for_pages(one))
                .count()
        })
        .sum()
}

struct Tabs {
    context: Rc<dyn RenderingContext>,
    opened: RefCell<Vec<WebView>>,
    crashes: Cell<usize>,
}

impl WebViewDelegate for Tabs {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_crashed(&self, _: WebView, _: String, _: Option<String>) {
        self.crashes.set(self.crashes.get() + 1);
    }

    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        let new = request
            .builder(self.context.clone())
            .delegate(parent.delegate())
            .build();
        self.opened.borrow_mut().push(new);
    }
}

fn spin(servo: &Servo, time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(2));
    }
}

fn wait(servo: &Servo, what: &str, is_done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !is_done() {
        assert!(
            Instant::now() < deadline,
            "{what}, with {} processes",
            count_processes()
        );
        spin(servo, Duration::from_millis(5));
    }
}

#[test]
fn processes_of_closed_pages_end() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    servo::KEEPS_SPARE_PROCESS.store(false, Ordering::Relaxed);
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            hard_fail: false,
            multiprocess: true,
            ..Opts::default()
        })
        .build();
    let port = serve();
    let tabs = Rc::new(Tabs {
        context: context.clone(),
        opened: Default::default(),
        crashes: Default::default(),
    });
    let open = |host: &str, path: &str| {
        WebViewBuilder::new(&servo, context.clone())
            .url(Url::parse(&format!("http://{host}:{port}/{path}")).unwrap())
            .delegate(tabs.clone())
            .build()
    };
    let has_title = |view: &WebView, title: &str| view.page_title().as_deref() == Some(title);

    // The tab of a script that never ends, beside one of another site.
    let calm = open("127.0.0.1", "calm");
    let stuck = open("127.0.0.2", "stuck");
    wait(&servo, "both are there", || {
        has_title(&calm, "calm") && has_title(&stuck, "stuck")
    });
    spin(&servo, Duration::from_secs(1));
    assert_eq!(count_processes(), 2);
    drop(stuck);
    wait(&servo, "the stuck one ends", || count_processes() == 1);

    // A frame like that.
    let frame = open("127.0.0.3", "frame");
    wait(&servo, "the frame is gone", || has_title(&frame, "removed"));
    assert_eq!(count_processes(), 3);
    wait(&servo, "its process ends", || count_processes() == 2);
    assert!(has_title(&frame, "removed"));
    drop(frame);
    wait(&servo, "the page around it ends", || count_processes() == 1);

    // One that is kept for going back stays. So does the one that a closed tab had shared.
    calm.load(Url::parse(&format!("http://127.0.0.2:{port}/calm?2")).unwrap());
    wait(&servo, "the next page is there", || {
        calm.url().is_some_and(|url| url.query() == Some("2")) && count_processes() == 2
    });
    let opener = open("127.0.0.3", "opener");
    wait(&servo, "a tab was opened", || {
        tabs.opened
            .borrow()
            .first()
            .is_some_and(|new| has_title(new, "calm"))
    });
    assert_eq!(count_processes(), 3);
    drop(opener);
    spin(&servo, LONG);
    assert_eq!(count_processes(), 3);
    calm.go_back(1);
    wait(&servo, "the page is back", || has_title(&calm, "back"));
    let opened = tabs.opened.borrow()[0].clone();
    let answer = Rc::new(Cell::new(false));
    let has_answered = answer.clone();
    opened.evaluate_javascript("1", move |result| has_answered.set(result.is_ok()));
    wait(&servo, "the opened tab still answers", || answer.get());

    drop(opened);
    tabs.opened.borrow_mut().clear();
    drop(calm);
    wait(&servo, "all end", || count_processes() == 0);
    assert_eq!(tabs.crashes.get(), 0, "ending them is no crash");
}
