//! Message ports that go from the process of one site to those of others: in a message to a window,
//! within a message to another port, on to a third site while something is on its way to them, as the
//! ends of a stream, and one within the other without end.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, RenderingContext, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TOP: &str = r#"<!DOCTYPE html><title>started</title><body><script>
const at = host => `http://${host}:${location.port}/`;
const frame = (host, name) => new Promise(done => {
    const frame = document.createElement("iframe");
    frame.src = at(host) + name;
    frame.onload = () => done(frame.contentWindow);
    document.body.append(frame);
});
const results = [];
onmessage = event => note(event.data);
const note = result => {
    results.push(result);
    if (results.length == 3) document.title = results.sort().join(" ");
};
(async () => {
    const second = await frame("127.0.0.2", "second");
    const third = await frame("127.0.0.3", "third");
    // Ports in messages that wait in other ports, so many that no thread of the browser has enough
    // stack for them. They do not arrive, and the browser goes on.
    const turn = new MessageChannel();
    let inner = new MessageChannel().port2;
    for (let level = 0; level < 2000; level++) {
        const { port1, port2 } = new MessageChannel();
        port1.postMessage("", [inner]);
        inner = port2;
        turn.port2.postMessage("");
        await new Promise(done => turn.port1.onmessage = done);
    }
    second.postMessage("nested", "*", [inner]);

    const { port1, port2 } = new MessageChannel();
    port1.onmessage = event => {
        if (event.ports.length) {
            third.postMessage("port", "*", [event.ports[0]]);
        } else {
            note(event.data);
        }
    };
    second.postMessage("port", "*", [port2]);

    // Written before and after the stream has gone to the other site.
    const { readable, writable } = new TransformStream();
    const writer = writable.getWriter();
    writer.write("a");
    const back = new MessageChannel();
    back.port1.onmessage = event => note(event.data);
    third.postMessage({ readable, port: back.port2 }, "*", [readable, back.port2]);
    await writer.write("b");
    writer.close();
})();
</script></body>"#;

const SECOND: &str = r#"<!DOCTYPE html><script>
onmessage = event => {
    if (event.data != "port") return parent.postMessage("nested ports have arrived", "*");
    const top = event.ports[0];
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = event => top.postMessage(event.data);
    port1.postMessage("early");
    top.postMessage("inner", [port2]);
    port1.postMessage("late");
};
</script>"#;

const THIRD: &str = r#"<!DOCTYPE html><script>
onmessage = async ({ data, ports }) => {
    if (data == "port") {
        ports[0].onmessage = event => ports[0].postMessage("third:" + event.data);
        return;
    }
    let text = "stream:";
    const reader = data.readable.getReader();
    for (let part; !(part = await reader.read()).done;) text += part.value;
    data.port.postMessage(text);
};
</script>"#;

fn serve() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let Some(Ok(first)) = lines.next() else {
                continue;
            };
            while lines
                .next()
                .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
            {}
            let body = match first.split(' ').nth(1) {
                Some("/") => TOP,
                Some("/second") => SECOND,
                _ => THIRD,
            };
            // Fails when the browser has closed the connection.
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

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

#[test]
fn ports_go_from_site_to_site() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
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
    let page = Rc::new(Page::default());
    let address = format!("http://127.0.0.1:{}/", serve());
    let _view = WebViewBuilder::new(&servo, context)
        .url(Url::parse(&address).unwrap())
        .delegate(page.clone())
        .build();
    let expected = "stream:ab third:early third:late";
    let deadline = Instant::now() + Duration::from_secs(20);
    while *page.0.borrow() != expected {
        assert!(Instant::now() < deadline, "only {:?}", page.0.borrow());
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(2));
    }
}
