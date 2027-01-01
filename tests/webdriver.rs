//! Drives the browser as Selenium does: `sanderling --webdriver`, over HTTP.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const ELEMENT: &str = "element-6066-11e4-a52e-4f735466cecf";

const SHOP: &str = r##"<!DOCTYPE html><title>Shop</title><body style="margin: 0">
<input id="name"><input id="fixed" readonly value="fixed"><input id="file" type="file">
<a id="card" href="#card" onclick="said.textContent = 'Card'"><div style="height: 40px"></div></a>
<button id="ask" onclick="said.textContent = confirm('Sure?')">Ask</button>
<p id="said"></p>
<div style="height: 3000px"></div>
<iframe id="frame" src="/frame" style="margin: 30px; border: 7px solid"></iframe>
<div style="height: 3000px"></div>
<script>file.onchange = () => said.textContent = file.files[0].name</script>"##;

const FRAME: &str = r##"<!DOCTYPE html><title>Frame</title>
<button id="press" onclick="this.textContent = `Pressed ${event.isTrusted}`">Press</button>
<button id="leave" onclick="parent.document.querySelector('iframe').remove()">Leave</button>"##;

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || answer(stream));
        }
    });
    address
}

fn answer(mut stream: TcpStream) {
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
    let first = lines.next().and_then(Result::ok).unwrap_or_default();
    while lines.next().and_then(Result::ok).is_some_and(|line| !line.is_empty()) {}
    let body = match first.split(' ').nth(1) {
        Some("/shop") => SHOP,
        Some("/frame") => FRAME,
        Some("/alert") => "<title>Alert</title><script>alert('Hello'); document.title = 'Later'</script>",
        Some("/bare") => "<input id=bare type=button onclick='document.title = `Clicked`'>",
        _ => "<title>Other</title><p id=other>Other</p>",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
         Set-Cookie: secret=1; HttpOnly\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
}

struct Driver {
    process: Child,
    address: String,
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Driver {
    fn start(options: &[&str]) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_sanderling"))
            .arg("--webdriver=0")
            .args(options)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let address = line.trim().rsplit("http://").next().unwrap().to_owned();
        Self { process, address }
    }

    fn send(&self, method: &str, path: &str, body: &str, headers: &str) -> (u16, Value) {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str::<Value>(body).unwrap()["value"].take())
    }

    fn open(&self) -> Session<'_> {
        let host = format!("Host: {}\r\n", self.address);
        let (status, value) = self.send("POST", "/session", r#"{"capabilities":{}}"#, &host);
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["capabilities"]["browserName"], "sanderling");
        let path = format!("/session/{}", value["sessionId"].as_str().unwrap());
        Session { driver: self, host, path }
    }
}

struct Session<'a> {
    driver: &'a Driver,
    host: String,
    path: String,
}

impl Session<'_> {
    fn ask(&self, method: &str, path: &str, body: Value) -> Result<Value, String> {
        let path = format!("{}{path}", self.path);
        let body = if method == "POST" { body.to_string() } else { String::new() };
        let (status, value) = self.driver.send(method, &path, &body, &self.host);
        match status {
            200 => Ok(value),
            _ => Err(value["error"].as_str().unwrap().to_owned()),
        }
    }

    fn get(&self, path: &str) -> Value {
        self.ask("GET", path, Value::Null).unwrap()
    }

    fn post(&self, path: &str, body: Value) -> Value {
        self.ask("POST", path, body).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    fn go(&self, address: &str) {
        self.post("/url", json!({ "url": address }));
    }

    /// The path of an element.
    fn find(&self, selector: &str) -> String {
        let found = self.post("/element", json!({ "using": "css selector", "value": selector }));
        format!("/element/{}", found[ELEMENT].as_str().unwrap())
    }

    fn click(&self, selector: &str) {
        self.post(&format!("{}/click", self.find(selector)), json!({}));
    }

    fn type_into(&self, selector: &str, text: &str) {
        self.post(&format!("{}/value", self.find(selector)), json!({ "text": text }));
    }

    fn text(&self, selector: &str) -> Value {
        self.get(&format!("{}/text", self.find(selector)))
    }

    fn run(&self, script: &str) -> Value {
        self.post("/execute/sync", json!({ "script": script, "args": [] }))
    }

    fn enter(&self, selector: &str) {
        let name = self.find(selector)["/element/".len()..].to_owned();
        self.post("/frame", json!({ "id": { ELEMENT: name } }));
    }
}

#[test]
fn a_program_can_drive_pages() {
    let server = serve();
    let driver = Driver::start(&[]);
    let session = driver.open();
    session.go(&format!("{server}/shop"));
    assert_eq!(session.get("/title"), "Shop");
    assert_eq!(session.run("return navigator.webdriver"), true);
    session.type_into("#name", "Ann");
    session.type_into("#fixed", "Ann");
    assert_eq!(session.run("return [document.all.name.value, fixed.value]"), json!(["Ann", "fixed"]));
    // The lines of this link have no area, only the block in it.
    session.click("#card");
    assert_eq!(session.text("#said"), "Card");

    // In a frame far below, whose places are not those of the page.
    session.enter("#frame");
    session.click("#press");
    assert_eq!(session.text("#press"), "Pressed true");
    // Nobody answers for the click then.
    let start = Instant::now();
    session.click("#leave");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_eq!(session.ask("GET", "/title", Value::Null).map(|_| ()), Ok(()));
    let find = json!({ "using": "css selector", "value": "#press" });
    assert_eq!(session.ask("POST", "/element", find).unwrap_err(), "no such window");
    session.post("/frame", json!({ "id": null }));

    // Questions of the page, also while it loads.
    session.click("#ask");
    assert_eq!(session.get("/alert/text"), "Sure?");
    session.post("/alert/accept", json!({}));
    assert_eq!(session.text("#said"), "true");
    session.go(&format!("{server}/alert"));
    assert_eq!(session.get("/alert/text"), "Hello");
    session.post("/alert/dismiss", json!({}));

    // The page before does not get the clicks, also if there is hardly anything to see on this one.
    for _ in 0..3 {
        session.go(&format!("{server}/shop"));
        session.click("#card");
        session.go(&format!("{server}/bare"));
        let start = Instant::now();
        session.click("#bare");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        assert_eq!(session.get("/title"), "Clicked");
    }

    // What is gone is said to be gone.
    session.go(&format!("{server}/shop"));
    let button = session.find("#ask");
    session.go(&format!("{}/other", server.replace("127.0.0.1", "localhost")));
    let answer = session.ask("GET", &format!("{button}/name"), Value::Null);
    assert_eq!(answer.unwrap_err(), "stale element reference");
    let nowhere = session.ask("POST", "/url", json!({ "url": "http://127.0.0.1:1/" }));
    assert_eq!(nowhere.unwrap_err(), "unknown error");
}

#[test]
fn sessions_know_nothing_of_each_other() {
    let server = serve();
    let driver = Driver::start(&[]);
    let (first, second) = (driver.open(), driver.open());
    let cookies = |session: &Session| session.get("/cookie").as_array().unwrap().len();
    first.go(&format!("{server}/other"));
    first.post("/cookie", json!({ "cookie": { "name": "mine", "value": "1" } }));
    // The program sees the one that the page must not see.
    assert_eq!(cookies(&first), 2);
    assert_eq!(first.run("return document.cookie"), "mine=1");
    second.go(&format!("{server}/other"));
    assert_eq!(cookies(&second), 1);
    first.ask("DELETE", "/cookie", Value::Null).unwrap();
    assert_eq!(cookies(&first), 0);

    // Ending one leaves the other.
    first.ask("DELETE", "", Value::Null).unwrap();
    assert_eq!(first.ask("GET", "/title", Value::Null).unwrap_err(), "invalid session id");
    assert_eq!(second.get("/title"), "Other");
}

#[test]
fn files_need_an_option() {
    let server = serve();
    let folder = std::env::temp_dir().join(format!("sanderling-webdriver-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("bird.html");
    std::fs::write(&file, "<title>Bird</title>").unwrap();
    let address = url::Url::from_file_path(&file).unwrap();
    for (options, is_allowed) in [(&[][..], false), (&["--allow-files"][..], true)] {
        let driver = Driver::start(options);
        let session = driver.open();
        let opened = session.ask("POST", "/url", json!({ "url": address.as_str() }));
        assert_eq!(opened.is_ok(), is_allowed);
        assert_eq!(session.get("/title") == "Bird", is_allowed);
        session.go(&format!("{server}/shop"));
        let choose = format!("{}/value", session.find("#file"));
        let _ = session.ask("POST", &choose, json!({ "text": file.to_str().unwrap() }));
        let said = session.text("#said");
        assert_eq!(said, if is_allowed { "bird.html" } else { "" });
    }
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn web_pages_cannot_drive_it() {
    let driver = Driver::start(&[]);
    let host = format!("Host: {}\r\n", driver.address);
    for headers in [
        format!("{host}Origin: https://evil.test\r\n"),
        format!("{host}Sec-Fetch-Site: cross-site\r\n"),
        format!("{host}Content-Type: text/plain\r\n"),
        "Host: evil.test\r\n".into(),
    ] {
        let (status, _) = driver.send("POST", "/session", r#"{"capabilities":{}}"#, &headers);
        assert_eq!(status, 403, "{headers}");
    }
    // The answer arrives whether the content is long, comes in pieces, or never does.
    let long = " ".repeat(60_000);
    for (content, piece) in [(long.as_str(), 60_000), (r#"{"capabilities":{}}"#, 1), ("", 1)] {
        let length = content.len().max(1);
        let mut stream = TcpStream::connect(&driver.address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        stream.set_nodelay(true).unwrap();
        let head = format!(
            "POST /session HTTP/1.1\r\n{host}Origin: https://evil.test\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).unwrap();
        for piece in content.as_bytes().chunks(piece) {
            thread::sleep(Duration::from_millis(1));
            stream.write_all(piece).unwrap();
        }
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    }
    assert_eq!(driver.send("GET", "/status", "", &host).1["ready"], true);
}
