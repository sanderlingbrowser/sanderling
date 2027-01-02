//! Checks that pages use a file again that their site has loaded before, but not one that only pages
//! of another site have loaded, wherever they ask for it.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebViewBuilder};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);
const HERE: &str = "127.0.0.1";
const THERE: &str = "localhost";

type Requests = Arc<Mutex<Vec<String>>>;

/// The pages say `done` in their titles once they have the file.
fn answer(mut stream: TcpStream, requests: &Requests) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let mut host = String::new();
    loop {
        let line = lines.next().unwrap_or(Ok(String::new()))?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(": ")
            && name.eq_ignore_ascii_case("host")
        {
            host = value.to_owned();
        }
    }
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    let port = host.rsplit(':').next().unwrap_or_default();
    requests.lock().unwrap().push(path.clone());
    let file = format!("http://{HERE}:{port}/file.js");
    let (kind, control, body) = match &*path {
        "/file.js" => (
            "text/javascript",
            "max-age=3600",
            "globalThis.has = 'done'".to_owned(),
        ),
        "/page" => (
            "text/html",
            "no-store",
            format!("<script src={file}></script><script>document.title = has</script>"),
        ),
        "/fetch" => (
            "text/html",
            "no-store",
            format!(
                "<script>fetch('{file}', {{ mode: 'no-cors' }}).then(answer => answer.type)
                .then(type => document.title = 'done')</script>"
            ),
        ),
        "/worker.js" => (
            "text/javascript",
            "no-store",
            format!("importScripts('{file}'); postMessage(has)"),
        ),
        "/worker" => (
            "text/html",
            "no-store",
            "<script>new Worker('worker.js').onmessage = event => document.title = event.data</script>"
                .to_owned(),
        ),
        "/inside" => (
            "text/html",
            "no-store",
            format!("<script src={file}></script><script>parent.postMessage(has, '*')</script>"),
        ),
        _ if path.starts_with("/around-") => (
            "text/html",
            "no-store",
            format!(
                "<script>onmessage = event => document.title = event.data</script>
                <iframe src=http://{}:{port}/inside></iframe>",
                &path["/around-".len()..]
            ),
        ),
        _ => ("text/plain", "no-store", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nCache-Control: {control}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

struct Browser {
    servo: Servo,
    context: Rc<dyn RenderingContext>,
    requests: Requests,
    port: u16,
}

impl Browser {
    /// How often the server is asked for the file while this page loads.
    fn asked(&self, host: &str, page: &str) -> usize {
        self.requests.lock().unwrap().clear();
        let address = format!("http://{host}:{}{page}", self.port);
        let view = WebViewBuilder::new(&self.servo, self.context.clone())
            .url(Url::parse(&address).unwrap())
            .build();
        let deadline = Instant::now() + TIMEOUT;
        while view.page_title().as_deref() != Some("done") {
            assert!(
                Instant::now() < deadline,
                "{address}: {:?}",
                view.page_title()
            );
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|path| *path == "/file.js").count()
    }
}

#[test]
fn sites_do_not_share_files() {
    let listener = TcpListener::bind((HERE, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Requests::default();
    let server_requests = requests.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let requests = server_requests.clone();
            // Fails when the browser has closed the connection.
            thread::spawn(move || answer(stream.unwrap(), &requests));
        }
    });
    let browser = Browser {
        servo: ServoBuilder::default().build(),
        context: Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap()),
        requests,
        port,
    };

    // The first page of the site loads it, for all kinds of requests.
    assert_eq!(browser.asked(HERE, "/page"), 1);
    for page in ["/page", "/fetch", "/worker", "/around-localhost"] {
        assert_eq!(browser.asked(HERE, page), 0, "{page}");
    }

    // It is new to another site, also in a frame of the first one.
    assert_eq!(browser.asked(THERE, "/around-127.0.0.1"), 1);
    for page in ["/page", "/fetch", "/worker", "/around-localhost"] {
        assert_eq!(browser.asked(THERE, page), 0, "{page}");
    }
}
