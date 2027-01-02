//! Parts of a Blob, and parts of those: how large they are and what can be read of them, each time and
//! in each way. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(60);

const SCRIPT: &str = "(async () => {
    const all = '0123456789abcdefghijklmnopqrstuvwxyz';
    const seen = [];
    const read = async (name, part, expected) => {
        const check = (how, found) => {
            if (found !== expected) seen.push(`${name} ${how}: ${found} instead of ${expected}`);
        };
        for (const round of ['first', 'second']) {
            if (part.size !== expected.length) seen.push(`${name} ${round} size: ${part.size}`);
            check(`${round} text`, await part.text());
            const buffer = await part.arrayBuffer();
            check(`${round} buffer`, new TextDecoder().decode(buffer));
            check(`${round} stream`, await new Response(part.stream()).text());
            check(`${round} in another`, await new Blob([part]).text());
            check(`${round} copy`, await structuredClone(part).text());
            const address = URL.createObjectURL(part);
            check(`${round} address`, await (await fetch(address)).text());
            URL.revokeObjectURL(address);
        }
        if (part.size !== expected.length) seen.push(`${name} last size: ${part.size}`);
    };
    for (const is_outer_read_first of [false, true]) {
        for (const [from, to] of [[10, 20], [30, undefined], [-6, -1], [0, 36], [5, 5]]) {
            for (const [start, end] of [[0], [0, 3], [-2], [-99, -2], [2, 99], [3, 1], [99], [-15]]) {
                const outer = new Blob([all]).slice(from, to);
                const text = all.slice(from, to);
                const name = `${[from, to, start, end, is_outer_read_first]}`;
                if (is_outer_read_first) await read(`${name} outer`, outer, text);
                const inner = outer.slice(start, end);
                await read(name, inner, text.slice(start, end));
                await read(`${name} innermost`, inner.slice(1, -1), text.slice(start, end).slice(1, -1));
            }
        }
    }
    return seen.slice(0, 20).join('; ') || 'fine';
})()";

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
    crash: RefCell<Option<String>>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_crashed(&self, _: WebView, reason: String, _: Option<String>) {
        *self.crash.borrow_mut() = Some(reason);
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            assert_eq!(*self.page.crash.borrow(), None, "{what}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// What becomes of a promise in the page, as text.
    fn answer(&self, promise: &str) -> String {
        self.evaluate(&format!(
            "window.answer = undefined;
            (async () => await ({promise}))().then(
                (value) => answer = `${{value}}`,
                (error) => answer = `failed: ${{error}}`,
            );
            0"
        ));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let JSValue::String(text) = self.evaluate("window.answer") {
                return text;
            }
            assert!(Instant::now() < deadline, "no answer: {promise}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn evaluate(&self, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let result_in_callback = result.clone();
        self.webview.evaluate_javascript(script, move |value| {
            *result_in_callback.borrow_mut() = Some(value);
        });
        self.wait_until(script, || result.borrow().is_some());
        let result = result.borrow_mut().take().unwrap();
        result.unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }
}

#[test]
fn parts_have_their_size_and_no_more() {
    sanderling_crypto::provider().install_default().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 15\r\nConnection: close\r\n\r\n<!DOCTYPE html>",
            );
        }
    });
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 300)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    servo.setup_logging();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(Url::parse(&address).unwrap())
        .build();
    webview.show();
    let browser = Browser {
        servo,
        webview,
        page,
    };
    browser.wait_until("the page", || browser.page.is_loaded.get());

    assert_eq!(browser.answer(SCRIPT), "fine");
}
