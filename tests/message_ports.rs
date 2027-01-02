//! Message ports and broadcast channels: within a page, to workers of both kinds and back, to a frame
//! that is removed, and two ends that close at once. Each page reports its result through its title.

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

const TIMEOUT: Duration = Duration::from_secs(20);

/// A plain MessageChannel inside one page: entangle both ports, then route a message from one to
/// the other.
const CHANNEL: &str = r#"<!DOCTYPE html><title>started</title><script>
const { port1, port2 } = new MessageChannel();
port1.onmessage = event => { document.title = event.data; };
port2.postMessage("channel");
</script>"#;

/// A port transferred to a dedicated worker, messaged, and answered back through it. The worker
/// runs on its own thread with its own namespace, so completing the transfer into the worker's
/// router and routing between the page's port and the worker's port both cross processes.
const DEDICATED: &str = r#"<!DOCTYPE html><title>started</title><script>
const source = `onmessage = event => {
    const port = event.ports[0];
    port.onmessage = ev => port.postMessage("dedicated:" + ev.data);
};`;
const worker = new Worker(URL.createObjectURL(new Blob([source])));
const { port1, port2 } = new MessageChannel();
worker.postMessage("take", [port2]);
port1.onmessage = event => { document.title = event.data; };
port1.postMessage("hi");
</script>"#;

/// A shared worker's port. The shared worker lives in its own process.
const SHARED: &str = r#"<!DOCTYPE html><title>started</title><script>
const source = `onconnect = event => {
    const port = event.ports[0];
    port.onmessage = ev => port.postMessage("shared:" + ev.data);
};`;
const worker = new SharedWorker(URL.createObjectURL(new Blob([source])));
worker.port.onmessage = event => { document.title = event.data; };
worker.port.postMessage("hi");
</script>"#;

/// Both ends of a channel close at almost the same time. Each close disentangles a port the page
/// manages; the page must still have set its title and the browser must not hang or crash.
const BOTH_CLOSE: &str = r#"<!DOCTYPE html><title>started</title><script>
const { port1, port2 } = new MessageChannel();
port1.onmessage = event => {
    document.title = event.data;
    port1.close();
    port2.close();
};
port2.postMessage("closed");
</script>"#;

/// A page that holds a port into a child frame, then removes the frame while still holding it. The
/// frame's global (and its router) go away under the page; the page must not hang or crash, and a
/// fresh channel it opens afterwards must still deliver.
const FRAME_EXIT: &str = r#"<!DOCTYPE html><title>started</title><body><script>
const frame = document.createElement("iframe");
frame.src = "/child";
const { port1, port2 } = new MessageChannel();
port1.onmessage = event => {
    if (event.data !== "child:hi") return;
    // The frame answered through the transferred port. Now drop it while we still hold port1,
    // then prove a brand-new channel still works.
    frame.remove();
    port1.postMessage("into the void");
    const fresh = new MessageChannel();
    fresh.port1.onmessage = ev => { document.title = ev.data; };
    fresh.port2.postMessage("survived");
};
frame.onload = () => frame.contentWindow.postMessage("port", "*", [port2]);
document.body.appendChild(frame);
</script></body>"#;

/// The event delivered on a port has no origin, as in other browsers, so nobody can claim one.
const ORIGIN: &str = r#"<!DOCTYPE html><title>started</title><script>
const { port1, port2 } = new MessageChannel();
port1.onmessage = event => {
    document.title = event.origin === "" ? "no origin" : "wrong:" + event.origin;
};
port2.postMessage("x");
</script>"#;

/// What waited in a port comes after the script that listens, not in the middle of it, in the order in
/// which it was sent, also if the port was given away meanwhile, and before the port is closed.
const WAITING: &str = r#"<!DOCTYPE html><title>started</title><script>
const wait = ms => new Promise(done => setTimeout(done, ms));
(async () => {
    const seen = [];
    const { port1, port2 } = new MessageChannel();
    port2.postMessage(1);
    port2.postMessage(2);
    await wait(50);
    port2.postMessage(3);
    const moved = new Promise(done => { onmessage = event => done(event.ports[0]); });
    postMessage("port", "*", [port1]);
    port2.postMessage(4);
    const port = await moved;
    port2.postMessage(5);
    await wait(50);
    const closed = new Promise(done => port.onclose = () => { seen.push("closed"); done(); });
    port.onmessage = ({ data }) => {
        seen.push(data);
        Promise.resolve().then(() => seen.push("then"));
        if (data === 1) { port2.postMessage(6); port2.close(); }
    };
    seen.push("listens");
    await Promise.race([closed, wait(5000)]);
    // Only once.
    await wait(100);
    document.title = seen.join();
})();
</script>"#;

/// An exception of any name can be sent.
const EXCEPTION: &str = r#"<!DOCTYPE html><title>started</title><script>
const { port1, port2 } = new MessageChannel();
port1.onmessage = ({ data }) => { document.title = data.name + ":" + data.message; };
port1.onmessageerror = () => { document.title = "not read"; };
port2.postMessage(new DOMException("why", "MyError"));
</script>"#;

/// A broadcast from a same-origin worker reaches the page.
const BROADCAST: &str = r#"<!DOCTYPE html><title>started</title><script>
const channel = new BroadcastChannel("c");
channel.onmessage = event => { document.title = event.data; };
const source = `const b = new BroadcastChannel("c"); b.postMessage("broadcast");`;
new Worker(URL.createObjectURL(new Blob([source])));
</script>"#;

/// Served at /child: takes the transferred port and answers once through it.
const CHILD: &str = r#"<!DOCTYPE html><script>
onmessage = event => {
    const port = event.ports[0];
    if (port) port.postMessage("child:hi");
};
</script>"#;

#[derive(Default)]
struct Page {
    title: RefCell<Option<String>>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.title.replace(title);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

fn serve(page: &'static str) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser has closed the connection.
            let _ = answer(stream.unwrap(), page);
        }
    });
    Url::parse(&url).unwrap()
}

fn answer(mut stream: TcpStream, page: &str) -> std::io::Result<()> {
    let mut first = String::new();
    let mut reader = BufReader::new(stream.try_clone()?);
    reader.read_line(&mut first)?;
    for line in reader.lines() {
        if line?.is_empty() {
            break;
        }
    }
    // The main page is served everywhere except the child-frame route.
    let body = if first.starts_with("GET /child") {
        CHILD
    } else {
        page
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Loads `page` and waits for its title to become something other than the starting values.
fn run(servo: &Servo, page: &'static str) -> String {
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    let delegate = Rc::new(Page::default());
    let _webview = WebViewBuilder::new(servo, context)
        .url(serve(page))
        .delegate(delegate.clone())
        .build();
    let start = Instant::now();
    let is_waiting = || {
        matches!(
            delegate.title.borrow().as_deref(),
            None | Some("" | "started")
        )
    };
    while is_waiting() && start.elapsed() < TIMEOUT {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
    let title = delegate.title.borrow().clone();
    title.unwrap_or_default()
}

/// All in one test, because a process can only have one browser.
#[test]
fn messages_arrive() {
    let servo = ServoBuilder::default()
        .preferences(Preferences::default())
        .build();
    let run = |page| run(&servo, page);
    assert_eq!(run(CHANNEL), "channel");
    assert_eq!(run(DEDICATED), "dedicated:hi");
    assert_eq!(run(SHARED), "shared:hi");
    assert_eq!(run(BOTH_CLOSE), "closed");
    assert_eq!(run(FRAME_EXIT), "survived");
    assert_eq!(run(ORIGIN), "no origin");
    assert_eq!(run(BROADCAST), "broadcast");
    assert_eq!(run(EXCEPTION), "MyError:why");
    assert_eq!(
        run(WAITING),
        "listens,1,then,2,then,3,then,4,then,5,then,6,then,closed"
    );
    // Waits for the shared worker without end, as all runs in one process here.
    std::mem::forget(servo);
}
