//! Drives the browser as Playwright and Puppeteer do: `sanderling --remote-debugging-port`, over
//! a WebSocket.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

const HOME: &str = r##"<!DOCTYPE html><title>Home</title><body style="margin: 0">
<button id="press" style="position: absolute; left: 20px; top: 20px; width: 100px; height: 30px"
  onclick="this.textContent = `Pressed ${event.isTrusted}`">Press</button>
<iframe src="/frame" style="position: absolute; top: 100px"></iframe>
<script>window.secret = 7; console.log('hello')</script>"##;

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
    let (status, body) = match first.split(' ').nth(1) {
        Some("/") => (200, HOME),
        Some("/frame") => (200, "<!DOCTYPE html><title>Frame</title>In a frame"),
        Some("/ask") => (200, "<!DOCTYPE html><button onclick='document.title = confirm(`Sure?`)'>Ask</button>"),
        _ => (404, "<!DOCTYPE html><title>Missing</title>"),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
         Content-Security-Policy: default-src 'self' 'unsafe-inline'; require-trusted-types-for 'script'\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
}

struct Browser {
    process: Child,
    /// Of the WebSocket for the whole browser.
    address: String,
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Browser {
    fn start() -> Self {
        Self::start_with(&[])
    }

    fn start_with(environment: &[(&str, &str)]) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_sanderling"))
            .arg("--remote-debugging-port=0")
            .envs(environment.iter().copied())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stderr.take().unwrap()).lines();
        let address = lines
            .by_ref()
            .map_while(Result::ok)
            .find_map(|line| Some(line.strip_prefix("DevTools listening on ")?.to_owned()))
            .unwrap();
        // Nothing may wait because nobody reads.
        thread::spawn(move || lines.map_while(Result::ok).for_each(|line| eprintln!("{line}")));
        Self { process, address }
    }

    fn host(&self) -> &str {
        self.address["ws://".len()..].split('/').next().unwrap()
    }

    fn get(&self, path: &str, headers: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(self.host()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(90))).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\n{headers}Connection: close\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.to_owned())
    }

    fn connect(&self) -> Program {
        self.try_connect(&self.address, None).unwrap()
    }

    fn try_connect(&self, address: &str, origin: Option<&str>) -> Result<Program, String> {
        let stream = TcpStream::connect(self.host()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(90))).unwrap();
        let mut request = address.into_client_request().unwrap();
        if let Some(origin) = origin {
            request.headers_mut().insert("origin", origin.parse().unwrap());
        }
        match tungstenite::client(request, stream) {
            Ok((socket, _)) => Ok(Program { socket, last: 0, events: VecDeque::new() }),
            Err(error) => Err(error.to_string()),
        }
    }
}

struct Program {
    socket: WebSocket<TcpStream>,
    last: u64,
    events: VecDeque<Value>,
}

impl Program {
    fn read(&mut self) -> Value {
        loop {
            if let Message::Text(text) = self.socket.read().unwrap() {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    /// Sends without waiting for the answer.
    fn send(&mut self, session: &str, method: &str, params: Value) -> u64 {
        self.last += 1;
        let mut message = json!({ "id": self.last, "method": method, "params": params });
        if !session.is_empty() {
            message["sessionId"] = session.into();
        }
        self.socket.send(Message::text(message.to_string())).unwrap();
        self.last
    }

    fn answer(&mut self, id: u64) -> Result<Value, String> {
        // It may have come while something else was waited for.
        let mut early = self.events.iter().position(|message| message["id"] == id);
        loop {
            let early = early.take().and_then(|index| self.events.remove(index));
            let mut message = early.unwrap_or_else(|| self.read());
            if message["id"] != id {
                self.events.push_back(message);
            } else if let Some(text) = message["error"]["message"].as_str() {
                return Err(text.to_owned());
            } else {
                return Ok(message["result"].take());
            }
        }
    }

    fn ask(&mut self, session: &str, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send(session, method, params);
        self.answer(id)
    }

    fn call(&mut self, session: &str, method: &str, params: Value) -> Value {
        self.ask(session, method, params).unwrap_or_else(|error| panic!("{method}: {error}"))
    }

    /// The next event that fits, also one that has come already.
    fn wait(&mut self, session: &str, method: &str, fits: impl Fn(&Value) -> bool) -> Value {
        let mut index = 0;
        loop {
            while index >= self.events.len() {
                let message = self.read();
                self.events.push_back(message);
            }
            let event = &self.events[index];
            let is_for = event["sessionId"].as_str().unwrap_or_default() == session;
            if is_for && event["method"] == method && fits(&event["params"]) {
                return self.events.remove(index).unwrap()["params"].take();
            }
            index += 1;
        }
    }

    /// A new tab, and the session for it.
    fn open(&mut self, context: &Value) -> String {
        let mut params = json!({ "url": "about:blank" });
        if !context.is_null() {
            params["browserContextId"] = context.clone();
        }
        let target = self.call("", "Target.createTarget", params);
        let params = json!({ "targetId": target["targetId"], "flatten": true });
        let session = self.call("", "Target.attachToTarget", params)["sessionId"].take();
        let session = session.as_str().unwrap().to_owned();
        for domain in ["Page", "Runtime", "Network"] {
            self.call(&session, &format!("{domain}.enable"), json!({}));
        }
        self.call(&session, "Page.setLifecycleEventsEnabled", json!({ "enabled": true }));
        session
    }

    fn go(&mut self, session: &str, address: &str) -> Value {
        let answer = self.call(session, "Page.navigate", json!({ "url": address }));
        // The empty page before it says that it has loaded, too.
        self.wait(session, "Page.lifecycleEvent", |params| {
            params["name"] == "load" && params["loaderId"] == answer["loaderId"]
        });
        answer
    }

    fn run(&mut self, session: &str, script: &str) -> Value {
        let params = json!({ "expression": script, "returnByValue": true, "awaitPromise": true });
        let answer = self.call(session, "Runtime.evaluate", params);
        assert!(answer["exceptionDetails"].is_null(), "{script}: {answer}");
        answer["result"]["value"].clone()
    }

    fn click(&mut self, session: &str, x: f64, y: f64) -> u64 {
        for kind in ["mouseMoved", "mousePressed"] {
            let params = json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 });
            self.call(session, "Input.dispatchMouseEvent", params);
        }
        let params =
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 });
        self.send(session, "Input.dispatchMouseEvent", params)
    }
}

#[test]
fn a_program_can_drive_pages() {
    let site = serve();
    let browser = Browser::start();
    let mut program = browser.connect();
    let version = program.call("", "Browser.getVersion", json!({}));
    assert!(version["product"].as_str().unwrap().starts_with("Sanderling/"));
    let tab = program.open(&Value::Null);

    let answer = program.go(&tab, &format!("{site}/"));
    assert!(answer["errorText"].is_null());
    let is_page = |params: &Value| params["requestId"] == answer["loaderId"];
    let response = program.wait(&tab, "Network.responseReceived", is_page);
    assert_eq!(response["response"]["status"], 200);
    program.wait(&tab, "Runtime.consoleAPICalled", |params| {
        params["args"][0]["value"].as_str().is_some_and(|text| text.contains("hello"))
    });
    let tree = program.call(&tab, "Page.getFrameTree", json!({}));
    let main = tree["frameTree"]["frame"]["id"].clone();
    assert_eq!(tree["frameTree"]["childFrames"].as_array().unwrap().len(), 1);

    assert_eq!(program.run(&tab, "new Promise(done => setTimeout(() => done(secret), 10))"), 7);
    let failure = program.call(&tab, "Runtime.evaluate", json!({ "expression": "none.at.all" }));
    assert_eq!(failure["exceptionDetails"]["exception"]["className"], "ReferenceError");

    // An object that stays in the page, and a function that gets it.
    let button = json!({ "expression": "document.querySelector('#press')" });
    let button = program.call(&tab, "Runtime.evaluate", button);
    let object = &button["result"]["objectId"];
    let params = json!({
        "functionDeclaration": "function (more) { return this.id + more }",
        "objectId": object, "arguments": [{ "value": "ed" }], "returnByValue": true,
    });
    let answer = program.call(&tab, "Runtime.callFunctionOn", params);
    assert_eq!(answer["result"]["value"], "pressed");

    let click = program.click(&tab, 60.0, 35.0);
    program.answer(click).unwrap();
    assert_eq!(program.run(&tab, "press.textContent"), "Pressed true");

    // The scripts of a program stay out of the page, and may use `eval` whatever the page allows.
    let params = json!({ "frameId": main, "worldName": "tool" });
    let world = program.call(&tab, "Page.createIsolatedWorld", params)["executionContextId"].take();
    let params = json!({
        "expression": "var mine = eval('1 + 1'); [typeof secret, document.title, mine]",
        "contextId": world, "returnByValue": true,
    });
    let answer = program.call(&tab, "Runtime.evaluate", params);
    assert_eq!(answer["result"]["value"], json!(["undefined", "Home", 2]));
    assert_eq!(program.run(&tab, "typeof mine"), "undefined");
    // The page itself still may not, once the program's call is over.
    let later = "new Promise(done => setTimeout(() => { try { done(eval('1')) } catch (e) { done(e.name) } }))";
    assert_eq!(program.run(&tab, later), "EvalError");

    let answer = program.call(&tab, "Page.captureScreenshot", json!({ "format": "png" }));
    let data = answer["data"].as_str().unwrap();
    let picture = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    assert!(picture.starts_with(b"\x89PNG"));

    program.go(&tab, &format!("{site}/ask"));
    let click = program.click(&tab, 15.0, 15.0);
    let dialog = program.wait(&tab, "Page.javascriptDialogOpening", |_| true);
    assert_eq!(dialog["message"], "Sure?");
    program.call(&tab, "Page.handleJavaScriptDialog", json!({ "accept": true }));
    program.answer(click).unwrap();
    assert_eq!(program.run(&tab, "document.title"), "true");

    let answer = program.call(&tab, "Page.navigate", json!({ "url": "http://127.0.0.1:1/" }));
    assert!(answer["errorText"].is_string());
    let error = program.ask(&tab, "Page.navigate", json!({ "url": "file:///etc/hosts" }));
    assert!(error.is_err() || error.unwrap()["errorText"].is_string());
    assert!(program.ask(&tab, "Nothing.like", json!({})).unwrap_err().contains("Nothing.like"));
}

#[test]
fn a_program_can_answer_requests() {
    let site = serve();
    let browser = Browser::start();
    let mut program = browser.connect();
    let tab = program.open(&Value::Null);
    let pattern = json!({ "patterns": [{ "urlPattern": "*/own*" }] });
    program.call(&tab, "Fetch.enable", pattern);
    let base64 = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);

    let open = program.send(&tab, "Page.navigate", json!({ "url": format!("{site}/own") }));
    let paused = program.wait(&tab, "Fetch.requestPaused", |_| true);
    assert_eq!(paused["request"]["url"], format!("{site}/own"));
    assert_eq!(paused["resourceType"], "Document");
    let params = json!({
        "requestId": paused["requestId"], "responseCode": 200,
        "responseHeaders": [{ "name": "Content-Type", "value": "text/html" }],
        "body": base64("<!DOCTYPE html><title>Mine</title>"),
    });
    program.call(&tab, "Fetch.fulfillRequest", params.clone());
    assert!(program.ask(&tab, "Fetch.fulfillRequest", params).is_err());
    assert!(program.answer(open).unwrap()["errorText"].is_null());
    assert_eq!(program.run(&tab, "document.title"), "Mine");

    // What a request sends can be seen, and where it goes be changed.
    program.run(&tab, "void (window.answer = fetch('/own/1', { method: 'POST', body: 'hello' }))");
    let paused = program.wait(&tab, "Fetch.requestPaused", |_| true);
    assert_eq!(paused["request"]["postData"], "hello");
    let id = &paused["requestId"];
    let params = json!({ "requestId": id, "url": format!("{site}/frame"), "method": "GET" });
    program.call(&tab, "Fetch.continueRequest", params);
    let text = program.run(&tab, "answer.then(answer => answer.text())");
    assert!(text.as_str().unwrap().contains("In a frame"));

    // Not to where cloud machines keep their keys.
    program.run(&tab, "void (window.answer = fetch('/own/2').then(() => 'came', () => 'failed'))");
    let paused = program.wait(&tab, "Fetch.requestPaused", |_| true);
    let params = json!({ "requestId": paused["requestId"], "url": "http://169.254.169.254/latest" });
    program.call(&tab, "Fetch.continueRequest", params);
    assert_eq!(program.run(&tab, "answer"), "failed");

    // Nobody waits for a program that has lost interest.
    program.run(&tab, "void (window.answer = fetch('/own/3').then(answer => answer.status))");
    program.wait(&tab, "Fetch.requestPaused", |_| true);
    program.call(&tab, "Fetch.disable", json!({}));
    assert_eq!(program.run(&tab, "answer"), 404);
}

#[test]
fn contexts_know_nothing_of_each_other() {
    let site = serve();
    let browser = Browser::start();
    let mut program = browser.connect();
    let contexts = [(); 2].map(|()| {
        program.call("", "Target.createBrowserContext", json!({}))["browserContextId"].take()
    });
    let tabs = [&contexts[0], &contexts[1]].map(|context| program.open(context));
    for tab in &tabs {
        program.go(tab, &format!("{site}/"));
        assert_eq!(program.run(tab, "document.cookie + (localStorage.known ?? 'new')"), "new");
        program.run(tab, "document.cookie = 'a=1'; localStorage.known = 'old'");
    }
    let params = json!({ "browserContextId": contexts[0] });
    program.call("", "Target.disposeBrowserContext", params);
    assert!(program.ask(&tabs[0], "Runtime.evaluate", json!({ "expression": "1" })).is_err());
    assert_eq!(program.run(&tabs[1], "localStorage.known"), "old");

    // Another program cannot use the sessions of this one.
    let mut other = browser.connect();
    assert!(other.ask(&tabs[1], "Runtime.evaluate", json!({ "expression": "1" })).is_err());
}

#[test]
fn web_pages_cannot_connect() {
    let browser = Browser::start();
    let host = format!("Host: {}\r\n", browser.host());
    assert_eq!(browser.get("/json/version", &host).0, 200);
    for headers in [
        format!("{host}Origin: https://evil.test\r\n"),
        format!("{host}Sec-Fetch-Site: cross-site\r\n"),
        "Host: evil.test\r\n".into(),
    ] {
        assert_eq!(browser.get("/json/version", &headers).0, 403, "{headers}");
    }
    assert!(browser.try_connect(&browser.address, Some("https://evil.test")).is_err());
    let guessed = format!("ws://{}/devtools/browser/0", browser.host());
    assert!(browser.try_connect(&guessed, None).is_err());
}

/// A sound server with two speakers that nobody hears.
#[cfg(target_os = "linux")]
struct SoundServer {
    process: Child,
    folder: std::path::PathBuf,
    address: String,
}

#[cfg(target_os = "linux")]
impl Drop for SoundServer {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[cfg(target_os = "linux")]
impl SoundServer {
    /// None where PulseAudio is missing.
    fn start() -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("sanderling-speakers-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o700)).unwrap();
        let socket = folder.join("socket").display().to_string();
        let mut command = Command::new("pulseaudio");
        command
            .args(["-n", "--daemonize=no", "--use-pid-file=no", "--exit-idle-time=-1"])
            .args(["-L", &format!("module-native-protocol-unix auth-anonymous=1 socket={socket}")])
            .args(["-L", "module-null-sink sink_name=first"])
            .args(["-L", "module-null-sink sink_name=second"])
            .env("XDG_RUNTIME_DIR", &folder)
            .env("HOME", &folder)
            .stderr(Stdio::null());
        let process = command.spawn().ok()?;
        let server = Self { process, folder, address: format!("unix:{socket}") };
        let begin = std::time::Instant::now();
        while server.ask(&["set-default-sink", "first"]).is_none() {
            if begin.elapsed() > Duration::from_secs(20) {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
        Some(server)
    }

    fn ask(&self, words: &[&str]) -> Option<String> {
        let mut command = Command::new("pactl");
        command.args(words).env("HOME", &self.folder).env("PULSE_SERVER", &self.address);
        let output = command.output().ok()?;
        output.status.success().then(|| String::from_utf8(output.stdout).unwrap())
    }

    /// The speakers that play something now, in order.
    fn playing(&self) -> Vec<String> {
        let speakers = self.ask(&["list", "short", "sinks"]).unwrap();
        let sounds = self.ask(&["list", "short", "sink-inputs"]).unwrap();
        let names = sounds.lines().filter_map(|sound| {
            let number = sound.split('\t').nth(1)?;
            let line = speakers.lines().find(|line| line.split('\t').next() == Some(number))?;
            Some(line.split('\t').nth(1)?.to_owned())
        });
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    fn wait_for(&self, wanted: &[&str]) {
        let begin = std::time::Instant::now();
        while self.playing() != wanted {
            let playing = self.playing();
            assert!(begin.elapsed() < Duration::from_secs(20), "{playing:?}, not {wanted:?}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `setSinkId()` of elements and of an `AudioContext`. The made up speaker is one of the server.
#[cfg(target_os = "linux")]
#[test]
fn sound_goes_to_the_chosen_speaker() {
    let Some(server) = SoundServer::start() else {
        return eprintln!("there is no PulseAudio");
    };
    let browser = Browser::start_with(&[
        ("PULSE_SERVER", &server.address),
        ("SANDERLING_PRETEND_DEVICES", "1"),
        ("SANDERLING_ALLOW_CAPTURE", "1"),
        ("SANDERLING_PRETEND_SPEAKER", "second"),
    ]);
    let mut program = browser.connect();
    let session = &program.open(&Value::Null);
    program.go(session, &serve());
    let click = program.click(session, 400.0, 400.0);
    program.answer(click).unwrap();
    program.run(
        session,
        "(async () => {
            window.context = new AudioContext();
            window.tone = new OscillatorNode(context);
            tone.start();
            const live = context.createMediaStreamDestination();
            tone.connect(live);
            window.audio = new Audio();
            audio.srcObject = live.stream;
            await context.resume();
            await audio.play();
        })()",
    );
    // That of the context, which is silent, and that of the element.
    server.wait_for(&["first", "first"]);
    // A name works only once the page has heard of it.
    let refused = "audio.setSinkId('second').catch((error) => error.name + audio.sinkId)";
    assert_eq!(program.run(session, refused), "NotFoundError");
    let choose = "(async () => {
        const all = await navigator.mediaDevices.enumerateDevices();
        window.speaker = all.find((device) => device.kind === 'audiooutput').deviceId;
        await audio.setSinkId(speaker);
        return audio.sinkId === speaker && context.sinkId === '' && speaker !== 'second';
    })()";
    assert_eq!(program.run(session, choose), true);
    server.wait_for(&["first", "second"]);
    let both = "(async () => {
        const heard = new Promise((done) => context.onsinkchange = done);
        await context.setSinkId(speaker);
        await heard;
        return context.sinkId === speaker;
    })()";
    assert_eq!(program.run(session, both), true);
    server.wait_for(&["second", "second"]);
    let back = "(async () => {
        await audio.setSinkId('');
        await context.setSinkId({ type: 'none' });
        return audio.sinkId + context.sinkId.type;
    })()";
    assert_eq!(program.run(session, back), "none");
    server.wait_for(&["first"]);
}
