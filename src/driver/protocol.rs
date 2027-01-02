//! What programs connect to when they speak Chrome's protocol, as Playwright and Puppeteer do:
//! `sanderling --remote-debugging-port`. It has the names and the addresses that Chrome has.
//!
//! This process answers what is about the browser as a whole and about its tabs, and passes on the
//! rest. Each context, which is a profile of its own, is a browser process (`tabs.rs`) with an
//! empty profile that is deleted at the end, like the sessions of WebDriver. The first one is there
//! as soon as somebody connects, with one empty tab.
//!
//! Who may connect is the same as for WebDriver, see the module above this one.

use std::collections::HashMap;
use std::convert::Infallible;
use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use async_tungstenite::WebSocketStream;
use async_tungstenite::tokio::TokioAdapter;
use futures_util::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tungstenite::Message;
use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::{Role, WebSocketConfig};

use super::tabs::{Call, Line};
use super::{CLOSING_LIMIT, LONGEST, Options, refuse, version};
use crate::inspect::Failure;

/// Where it listens if nothing else is said, as Chrome does in most examples.
pub const PROTOCOL_PORT: u16 = 9222;
pub const TABS_OPTION: &str = "--devtools-tabs";
const MOST_CONTEXTS: usize = 64;
const MOST_CONNECTIONS: usize = 256;
/// The default context, which is never closed. Chrome gives it a name like the others.
const FIRST: usize = 0;

type Connection = u64;

enum News {
    Connected(Connection, mpsc::UnboundedSender<String>, Place),
    Said(Connection, String),
    Left(Connection),
    Line(usize, Line),
    Ended(usize),
    /// `/json/list` and the like.
    List(oneshot::Sender<Vec<Value>>),
}

/// What an address of a WebSocket stands for.
enum Place {
    Browser,
    Tab(String),
}

pub fn serve_protocol(port: u16, options: Options) -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|error| format!("could not listen on port {port}: {error}"))?;
        let port = listener.local_addr()?.port();
        let id = random_name()?;
        // Programs that start Chrome wait for this very line.
        eprintln!("\nDevTools listening on ws://127.0.0.1:{port}/devtools/browser/{id}");
        let (news, mut heard) = mpsc::unbounded_channel();
        let door = Door { port, id: id.into(), news: news.clone() };
        tokio::spawn(door.keep(listener));
        let mut hub = Hub {
            options,
            news,
            contexts: Vec::new(),
            connections: HashMap::new(),
            sessions: HashMap::new(),
            waiting: HashMap::new(),
            is_open: false,
            early: Vec::new(),
            last_call: 0,
            is_over: false,
        };
        while let Some(news) = heard.recv().await {
            hub.hear(news);
            if hub.is_over {
                break;
            }
        }
        for context in hub.contexts {
            context.close();
        }
        // The answer to the one who has closed it.
        tokio::time::sleep(Duration::from_millis(50)).await;
        Ok(())
    })
}

/// 32 letters that nobody can guess.
fn random_name() -> Result<String, Box<dyn Error>> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random numbers: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02X}")).collect())
}

// The way in

#[derive(Clone)]
struct Door {
    port: u16,
    id: std::sync::Arc<str>,
    news: mpsc::UnboundedSender<News>,
}

impl Door {
    async fn keep(self, listener: TcpListener) {
        let mut last = 0;
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // Such as too many open files, which can get better.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            // Small messages go back and forth.
            let _ = stream.set_nodelay(true);
            last += 1;
            let (door, number) = (self.clone(), last);
            tokio::spawn(async move {
                let answer = service_fn(move |request| {
                    let door = door.clone();
                    async move { Ok::<_, Infallible>(door.answer(request, number).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), answer)
                    .with_upgrades()
                    .await;
            });
        }
    }

    async fn answer(&self, request: Request<Incoming>, number: Connection) -> Response<Full<Bytes>> {
        if let Some(reason) = refuse(request.method(), request.headers(), self.port) {
            return reply(StatusCode::FORBIDDEN, reason.into());
        }
        let path = request.uri().path().trim_end_matches('/').to_owned();
        let place = match path.strip_prefix("/devtools/") {
            Some(path) => match path.split_once('/') {
                Some(("browser", id)) if id == &*self.id => Some(Place::Browser),
                Some(("page", id)) => Some(Place::Tab(id.to_owned())),
                _ => None,
            },
            None => None,
        };
        if let Some(place) = place {
            return self.upgrade(request, number, place).await;
        }
        let address = format!("ws://127.0.0.1:{}/devtools", self.port);
        let answer = match path.as_str() {
            "/json/version" => json!({
                "Browser": product(),
                "Protocol-Version": "1.3",
                "User-Agent": sanderling::identity::user_agent(),
                "webSocketDebuggerUrl": format!("{address}/browser/{}", self.id),
            }),
            "/json" | "/json/list" => {
                let (sender, receiver) = oneshot::channel();
                let _ = self.news.send(News::List(sender));
                let tabs = receiver.await.unwrap_or_default();
                let list = tabs.iter().map(|tab| {
                    let id = tab["targetId"].as_str().unwrap_or_default();
                    json!({
                        "id": id,
                        "type": tab["type"],
                        "title": tab["title"],
                        "url": tab["url"],
                        "description": "",
                        "webSocketDebuggerUrl": format!("{address}/page/{id}"),
                    })
                });
                list.collect()
            }
            _ => return reply(StatusCode::NOT_FOUND, "there is nothing here".into()),
        };
        let mut response = reply(StatusCode::OK, format!("{answer:#}"));
        let json = HeaderValue::from_static("application/json; charset=UTF-8");
        response.headers_mut().insert(header::CONTENT_TYPE, json);
        response
    }

    async fn upgrade(
        &self,
        request: Request<Incoming>,
        number: Connection,
        place: Place,
    ) -> Response<Full<Bytes>> {
        let is = |name, value: &str| {
            let found = request.headers().get(name).and_then(|found| found.to_str().ok());
            found.is_some_and(|found| found.to_ascii_lowercase().contains(value))
        };
        let key = request.headers().get(header::SEC_WEBSOCKET_KEY).cloned();
        let (Some(key), true) = (key, is(header::UPGRADE, "websocket")) else {
            return reply(StatusCode::BAD_REQUEST, "this address is for WebSockets".into());
        };
        let news = self.news.clone();
        tokio::spawn(async move {
            let Ok(stream) = hyper::upgrade::on(request).await else { return };
            let limits = WebSocketConfig::default()
                .max_message_size(Some(LONGEST))
                .max_frame_size(Some(LONGEST));
            let stream = TokioAdapter::new(TokioIo::new(stream));
            let socket = WebSocketStream::from_raw_socket(stream, Role::Server, Some(limits)).await;
            let (mut output, mut input) = socket.split();
            let (sender, mut texts) = mpsc::unbounded_channel::<String>();
            if news.send(News::Connected(number, sender, place)).is_err() {
                return;
            }
            let writing = tokio::spawn(async move {
                while let Some(text) = texts.recv().await {
                    if output.send(Message::text(text)).await.is_err() {
                        return;
                    }
                }
                let _ = output.close(None).await;
            });
            while let Some(Ok(message)) = input.next().await {
                match message {
                    Message::Text(text) => {
                        let _ = news.send(News::Said(number, text.to_string()));
                    }
                    Message::Close(_) => break,
                    // The library answers pings.
                    _ => {}
                }
            }
            let _ = news.send(News::Left(number));
            let _ = writing.await;
        });
        let mut response = reply(StatusCode::SWITCHING_PROTOCOLS, String::new());
        let headers = response.headers_mut();
        headers.remove(header::CONTENT_TYPE);
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        if let Ok(key) = HeaderValue::from_str(&derive_accept_key(key.as_bytes())) {
            headers.insert(header::SEC_WEBSOCKET_ACCEPT, key);
        }
        response
    }
}

fn reply(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=UTF-8"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn product() -> String {
    format!("{}/{}", sanderling::NAME, version())
}

// The browsers

/// A browser process with a profile of its own.
struct Context {
    name: String,
    child: Child,
    input: Option<ChildStdin>,
    /// As `Target` describes them, in the order in which they were opened.
    tabs: Vec<Value>,
    /// The connection that it ends with.
    owner: Option<Connection>,
}

impl Context {
    fn start(
        number: usize,
        options: Options,
        news: mpsc::UnboundedSender<News>,
        owner: Option<Connection>,
    ) -> Result<Self, Box<dyn Error>> {
        let name = random_name()?;
        let mut command = Command::new(std::env::current_exe()?);
        command.arg(TABS_OPTION);
        for (is_wanted, name) in [
            (options.show, "--show"),
            (options.left_monitor, "--left-monitor"),
            (options.allow_files, "--allow-files"),
            (options.ignore_certificates, "--ignore-certificate-errors"),
        ] {
            if is_wanted {
                command.arg(name);
            }
        }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let mut input = child.stdin.take();
        if let Some(input) = &mut input {
            writeln!(input, "{name}")?;
        }
        let output = child.stdout.take();
        std::thread::Builder::new().name("Context".into()).spawn(move || {
            for line in output.into_iter().flat_map(|output| BufReader::new(output).lines()) {
                let Ok(line) = line else { break };
                if let Ok(line) = serde_json::from_str(&line) {
                    let _ = news.send(News::Line(number, line));
                }
            }
            let _ = news.send(News::Ended(number));
        })?;
        Ok(Self { name, child, input, tabs: Vec::new(), owner })
    }

    fn send(&mut self, call: &Call) -> bool {
        let Ok(mut line) = serde_json::to_vec(call) else { return false };
        line.push(b'\n');
        self.input.as_mut().is_some_and(|input| input.write_all(&line).is_ok())
    }

    /// Ends the browser, also if it hangs. Nobody has to wait for it.
    fn close(mut self) {
        self.input.take();
        let wait = move || {
            let end = Instant::now() + CLOSING_LIMIT;
            while matches!(self.child.try_wait(), Ok(None)) {
                if Instant::now() > end {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let _ = std::thread::Builder::new().name("End".into()).spawn(wait);
    }
}

// The middle

struct Program {
    sender: mpsc::UnboundedSender<String>,
    /// The session that calls without one are for, if it has asked for a tab by its address.
    tab: Option<String>,
    /// Whether it hears of tabs that come and go.
    discovers: bool,
    /// The sessions for the whole browser that get all tabs by themselves. The empty name is the
    /// connection itself.
    attaches: HashMap<String, Waits>,
}

/// Whether new windows wait until a session has said what it wants in them.
type Waits = bool;

enum Session {
    /// The same as the connection itself.
    Browser(Connection),
    Tab { connection: Connection, context: usize, target: String, parent: String },
}

/// Who gets the answer to a call that was passed on.
struct Asker {
    connection: Connection,
    id: Value,
    session: Option<String>,
    context: usize,
}

struct Hub {
    options: Options,
    news: mpsc::UnboundedSender<News>,
    /// By number. Those that have ended are left empty.
    contexts: Vec<Slot>,
    connections: HashMap<Connection, Program>,
    sessions: HashMap<String, Session>,
    waiting: HashMap<u64, Asker>,
    /// Whether the first tab has been there. What programs say before that has to wait.
    is_open: bool,
    early: Vec<News>,
    last_call: u64,
    is_over: bool,
}

/// The place of a context, which keeps its number after it has ended.
struct Slot(Option<Context>);

impl Slot {
    fn close(self) {
        if let Some(context) = self.0 {
            context.close();
        }
    }
}

type Reply = Result<Value, Failure>;

impl Hub {
    fn hear(&mut self, news: News) {
        match news {
            News::Line(..) | News::Ended(_) => {}
            // Whoever asks for tabs right away should find one.
            _ if !self.is_open => {
                if self.contexts.is_empty() {
                    match Context::start(FIRST, self.options, self.news.clone(), None) {
                        Ok(context) => self.contexts.push(Slot(Some(context))),
                        Err(error) => {
                            eprintln!("sanderling: the browser did not start: {error}");
                            self.is_over = true;
                            return;
                        }
                    }
                    self.call(FIRST, None, "Sanderling.open", json!({ "url": "about:blank" }));
                }
                return self.early.push(news);
            }
            _ => {}
        }
        match news {
            News::Connected(number, sender, place) => self.connect(number, sender, place),
            News::Said(number, text) => self.take(number, &text),
            News::Left(number) => self.leave(number),
            News::Line(context, line) => {
                self.read(context, line);
                self.go_on();
            }
            News::Ended(context) => {
                self.end(context);
                self.go_on();
            }
            News::List(sender) => {
                let _ = sender.send(self.tabs());
            }
        }
    }

    fn go_on(&mut self) {
        if !self.is_open && self.context(FIRST).is_none_or(|context| !context.tabs.is_empty()) {
            self.is_open = true;
            for news in std::mem::take(&mut self.early) {
                self.hear(news);
            }
        }
    }

    fn context(&self, number: usize) -> Option<&Context> {
        self.contexts.get(number)?.0.as_ref()
    }

    fn context_mut(&mut self, number: usize) -> Option<&mut Context> {
        self.contexts.get_mut(number)?.0.as_mut()
    }

    fn tabs(&self) -> Vec<Value> {
        let contexts = self.contexts.iter().filter_map(|slot| slot.0.as_ref());
        contexts.flat_map(|context| context.tabs.iter().cloned()).collect()
    }

    fn find(&self, target: &str) -> Option<(usize, &Value)> {
        self.contexts.iter().enumerate().find_map(|(number, slot)| {
            let tab = slot.0.as_ref()?.tabs.iter().find(|tab| tab["targetId"] == target)?;
            Some((number, tab))
        })
    }

    // Programs

    fn connect(&mut self, number: Connection, sender: mpsc::UnboundedSender<String>, place: Place) {
        if self.connections.len() >= MOST_CONNECTIONS {
            return;
        }
        let program = Program { sender, tab: None, discovers: false, attaches: HashMap::new() };
        self.connections.insert(number, program);
        if let Place::Tab(target) = place {
            let session = self.attach(number, "", &target, false);
            match (session, self.connections.get_mut(&number)) {
                (Ok(session), Some(program)) => program.tab = Some(session),
                // Dropping it closes the connection.
                _ => drop(self.connections.remove(&number)),
            }
        }
    }

    fn leave(&mut self, number: Connection) {
        self.connections.remove(&number);
        let left: Vec<_> = (self.sessions.iter())
            .filter(|(_, session)| match session {
                Session::Browser(connection) | Session::Tab { connection, .. } => *connection == number,
            })
            .map(|(name, _)| name.clone())
            .collect();
        for session in left {
            self.detach(&session, false);
        }
        for index in 0..self.contexts.len() {
            if self.context(index).is_some_and(|context| context.owner == Some(number)) {
                self.dispose(index);
            }
        }
    }

    fn say(&self, connection: Connection, message: &Value) {
        if let Some(program) = self.connections.get(&connection) {
            let _ = program.sender.send(message.to_string());
        }
    }

    fn event(&self, connection: Connection, session: &str, method: &str, params: &Value) {
        let mut message = json!({ "method": method, "params": params });
        let is_own = self.connections.get(&connection).is_some_and(|it| it.tab.as_deref() == Some(session));
        if !session.is_empty() && !is_own {
            message["sessionId"] = session.into();
        }
        self.say(connection, &message);
    }

    fn answer(&self, connection: Connection, session: Option<&str>, id: &Value, reply: Reply) {
        let mut message = json!({ "id": id });
        match reply {
            Ok(value) => message["result"] = value,
            Err(Failure { code, message: text }) => {
                message["error"] = json!({ "code": code, "message": text });
            }
        }
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        self.say(connection, &message);
    }

    fn take(&mut self, connection: Connection, text: &str) {
        let Some(program) = self.connections.get(&connection) else { return };
        let Ok(mut message) = serde_json::from_str::<Value>(text) else {
            let failure = Failure { code: -32700, message: "JSON: message must be valid".into() };
            return self.answer(connection, None, &Value::Null, Err(failure));
        };
        let id = message["id"].take();
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = match message["params"].take() {
            Value::Null => json!({}),
            params => params,
        };
        let named = message["sessionId"].as_str().map(str::to_owned);
        let session = named.clone().or_else(|| program.tab.clone());
        let known = session.as_ref().map(|session| self.sessions.get(session));
        let context = match known {
            Some(Some(Session::Tab { connection: owner, context, target, .. })) if *owner == connection => {
                let is_ours = method.starts_with("Target.") || method.starts_with("Browser.");
                (!is_ours).then_some(*context).ok_or_else(|| target.clone())
            }
            Some(Some(Session::Browser(owner))) if *owner == connection => Err(String::new()),
            None => Err(String::new()),
            _ => {
                let message = "Session with given id not found.".into();
                let failure = Failure { code: -32001, message };
                return self.answer(connection, named.as_deref(), &id, Err(failure));
            }
        };
        let session_name = session.unwrap_or_default();
        match context {
            Ok(context) => {
                let asker = Asker { connection, id, session: named, context };
                self.call(context, Some((asker, session_name)), &method, params);
            }
            Err(target) => {
                let asker = |context| Asker { connection, id: id.clone(), session: named.clone(), context };
                if let Some(reply) = self.act(connection, &session_name, &target, &method, &params, asker) {
                    self.answer(connection, named.as_deref(), &id, reply);
                }
            }
        }
    }

    /// Passes a call on to a browser.
    fn call(&mut self, context: usize, asker: Option<(Asker, String)>, method: &str, params: Value) {
        self.last_call += 1;
        let id = self.last_call;
        let (asker, session) = asker.unzip();
        let session = session.filter(|session| !session.is_empty());
        if let Some(asker) = asker {
            self.waiting.insert(id, asker);
        }
        let call = Call { id, session, method: method.into(), params };
        let is_sent = self.context_mut(context).is_some_and(|context| context.send(&call));
        if !is_sent && let Some(asker) = self.waiting.remove(&id) {
            self.refuse(&asker);
        }
    }

    fn refuse(&self, asker: &Asker) {
        let failure = Failure::new("Target closed");
        self.answer(asker.connection, asker.session.as_deref(), &asker.id, Err(failure));
    }

    // What is about the browser and its tabs. None if the answer comes later.
    fn act(
        &mut self,
        connection: Connection,
        session: &str,
        own_target: &str,
        method: &str,
        params: &Value,
        asker: impl Fn(usize) -> Asker,
    ) -> Option<Reply> {
        let text = |name: &str| params.get(name).and_then(Value::as_str);
        let nothing = Ok(json!({}));
        let is_of_tab = !own_target.is_empty();
        // Without a context, the first.
        let context_of = |hub: &Self| match text("browserContextId") {
            None | Some("") => Ok(FIRST),
            Some(name) => (hub.contexts.iter())
                .position(|slot| slot.0.as_ref().is_some_and(|context| context.name == name))
                .ok_or_else(|| Failure::new("Failed to find browser context with id")),
        };
        let target = text("targetId").unwrap_or(own_target).to_owned();
        let no_target = || Failure::new("No target with given id found");
        Some(match method {
            "Browser.getVersion" => Ok(json!({
                "protocolVersion": "1.3",
                "product": product(),
                "revision": "",
                "userAgent": sanderling::identity::user_agent(),
                "jsVersion": "",
            })),
            "Browser.close" => {
                self.is_over = true;
                nothing
            }
            "Browser.getWindowForTarget" => {
                Ok(json!({ "windowId": 1, "bounds": { "left": 0, "top": 0, "width": 1280, "height": 720, "windowState": "normal" } }))
            }
            "Browser.getWindowBounds" => {
                Ok(json!({ "bounds": { "left": 0, "top": 0, "width": 1280, "height": 720, "windowState": "normal" } }))
            }
            // Pages have the size that `Emulation` gives them, and downloads are not kept.
            "Browser.setWindowBounds" | "Browser.setDownloadBehavior" | "Browser.setDockTile" => nothing,
            "Browser.grantPermissions" | "Browser.setPermission" => {
                Err(Failure::new("Sanderling cannot do this yet: giving pages permissions"))
            }
            "Browser.resetPermissions" => nothing,
            "Target.setDiscoverTargets" => {
                let is_on = params["discover"] == true;
                if let Some(program) = self.connections.get_mut(&connection) {
                    let was_on = std::mem::replace(&mut program.discovers, is_on);
                    if is_on && !was_on {
                        for tab in self.tabs() {
                            let params = json!({ "targetInfo": tab });
                            self.event(connection, session, "Target.targetCreated", &params);
                        }
                    }
                }
                nothing
            }
            // Pages have no parts that are targets of their own.
            "Target.setAutoAttach" if is_of_tab => nothing,
            "Target.setAutoAttach" => {
                let is_on = params["autoAttach"] == true;
                if is_on && params["flatten"] != true {
                    return Some(Err(Failure::new("Only flatten protocol is supported")));
                }
                let Some(program) = self.connections.get_mut(&connection) else { return None };
                if !is_on {
                    program.attaches.remove(session);
                } else if program
                    .attaches
                    .insert(session.to_owned(), params["waitForDebuggerOnStart"] == true)
                    .is_none()
                {
                    for tab in self.tabs() {
                        let target = tab["targetId"].as_str().unwrap_or_default();
                        let is_there = self.sessions.values().any(|it| {
                            matches!(it, Session::Tab { connection: other, target: known, parent, .. }
                                if *other == connection && known == target && parent == session)
                        });
                        if !is_there {
                            let _ = self.attach(connection, session, target, false);
                        }
                    }
                }
                nothing
            }
            "Target.getTargets" => Ok(json!({ "targetInfos": self.tabs() })),
            "Target.getTargetInfo" if target.is_empty() => {
                Ok(json!({ "targetInfo": {
                    "targetId": "browser", "type": "browser", "title": "", "url": "",
                    "attached": true, "canAccessOpener": false,
                } }))
            }
            "Target.getTargetInfo" => match self.find(&target) {
                Some((_, tab)) => Ok(json!({ "targetInfo": tab })),
                None => Err(no_target()),
            },
            "Target.attachToBrowserTarget" => {
                let name = match random_name() {
                    Ok(name) => name,
                    Err(error) => return Some(Err(Failure::new(error.to_string()))),
                };
                self.sessions.insert(name.clone(), Session::Browser(connection));
                Ok(json!({ "sessionId": name }))
            }
            "Target.attachToTarget" if params["flatten"] != true => {
                Err(Failure::new("Only flatten protocol is supported"))
            }
            "Target.attachToTarget" => {
                let parent = if is_of_tab { "" } else { session };
                self.attach(connection, parent, &target, false).map(|name| json!({ "sessionId": name }))
            }
            "Target.detachFromTarget" => {
                let name = text("sessionId").unwrap_or(session).to_owned();
                let is_own = match self.sessions.get(&name) {
                    Some(Session::Browser(owner) | Session::Tab { connection: owner, .. }) => {
                        *owner == connection
                    }
                    None => false,
                };
                if !is_own {
                    return Some(Err(Failure::new("No session with given id")));
                }
                self.detach(&name, true);
                nothing
            }
            "Target.createTarget" => {
                let context = match context_of(self) {
                    Ok(context) => context,
                    Err(failure) => return Some(Err(failure)),
                };
                self.call(context, Some((asker(context), String::new())), "Sanderling.open", params.clone());
                return None;
            }
            "Target.closeTarget" | "Target.activateTarget" => {
                let Some((context, _)) = self.find(&target) else {
                    return Some(Err(no_target()));
                };
                let method = match method {
                    "Target.closeTarget" => "Sanderling.close",
                    _ => "Sanderling.activate",
                };
                let params = json!({ "targetId": target });
                self.call(context, Some((asker(context), String::new())), method, params);
                return None;
            }
            "Target.getBrowserContexts" => {
                let contexts = self.contexts.iter().skip(1).filter_map(|slot| slot.0.as_ref());
                let names: Vec<_> = contexts.map(|context| context.name.as_str()).collect();
                Ok(json!({ "browserContextIds": names }))
            }
            "Target.createBrowserContext" => {
                if text("proxyServer").is_some_and(|proxy| !proxy.is_empty()) {
                    return Some(Err(Failure::new(
                        "Sanderling cannot do this yet: a proxy for one context",
                    )));
                }
                if self.contexts.iter().filter(|slot| slot.0.is_some()).count() >= MOST_CONTEXTS {
                    return Some(Err(Failure::new("There are too many contexts")));
                }
                let owner = (params["disposeOnDetach"] == true).then_some(connection);
                let number = self.contexts.len();
                match Context::start(number, self.options, self.news.clone(), owner) {
                    Ok(context) => {
                        let answer = json!({ "browserContextId": context.name });
                        self.contexts.push(Slot(Some(context)));
                        Ok(answer)
                    }
                    Err(error) => Err(Failure::new(format!("The browser did not start: {error}"))),
                }
            }
            "Target.disposeBrowserContext" => match context_of(self) {
                Ok(FIRST) => Err(Failure::new("The default context cannot be closed")),
                Ok(context) => {
                    self.dispose(context);
                    nothing
                }
                Err(failure) => Err(failure),
            },
            "Storage.getCookies" | "Storage.setCookies" | "Storage.clearCookies" => {
                let context = match context_of(self) {
                    Ok(context) => context,
                    Err(failure) => return Some(Err(failure)),
                };
                self.call(context, Some((asker(context), String::new())), method, params.clone());
                return None;
            }
            _ => Err(Failure::unknown_method(method)),
        })
    }

    /// Gives a program a view of a tab.
    fn attach(
        &mut self,
        connection: Connection,
        parent: &str,
        target: &str,
        waits: Waits,
    ) -> Result<String, Failure> {
        let (context, tab) =
            self.find(target).ok_or_else(|| Failure::new("No target with given id found"))?;
        let tab = tab.clone();
        let name = random_name().map_err(|error| Failure::new(error.to_string()))?;
        let session =
            Session::Tab { connection, context, target: target.into(), parent: parent.into() };
        self.sessions.insert(name.clone(), session);
        let params = json!({ "sessionId": name, "targetInfo": tab, "waitingForDebugger": waits });
        self.event(connection, parent, "Target.attachedToTarget", &params);
        let params = json!({ "sessionId": name, "targetId": target, "waits": waits });
        self.call(context, None, "Sanderling.attach", params);
        Ok(name)
    }

    fn detach(&mut self, name: &str, is_told: bool) {
        match self.sessions.remove(name) {
            Some(Session::Tab { connection, context, target, parent }) => {
                self.call(context, None, "Sanderling.detach", json!({ "sessionId": name }));
                if is_told {
                    let params = json!({ "sessionId": name, "targetId": target });
                    self.event(connection, &parent, "Target.detachedFromTarget", &params);
                }
            }
            Some(Session::Browser(connection)) => {
                if let Some(program) = self.connections.get_mut(&connection) {
                    program.attaches.remove(name);
                }
            }
            None => {}
        }
    }

    // Browsers

    fn read(&mut self, context: usize, line: Line) {
        let Line { id, session, method, value, error } = line;
        if let Some(id) = id {
            let Some(asker) = self.waiting.remove(&id) else { return };
            let reply = match error {
                Some((code, message)) => Err(Failure { code, message }),
                None => Ok(value.unwrap_or_else(|| json!({}))),
            };
            return self.answer(asker.connection, asker.session.as_deref(), &asker.id, reply);
        }
        let (Some(method), Some(params)) = (method, value) else { return };
        if let Some(session) = session {
            if let Some(Session::Tab { connection, .. }) = self.sessions.get(&session) {
                self.event(*connection, &session, &method, &params);
            }
            return;
        }
        self.follow(context, &method, params);
    }

    /// A tab has come, changed or gone.
    fn follow(&mut self, number: usize, method: &str, mut params: Value) {
        let Some(context) = self.context_mut(number) else { return };
        if method == "Target.targetDestroyed" {
            let target = params["targetId"].as_str().unwrap_or_default().to_owned();
            context.tabs.retain(|tab| tab["targetId"] != target.as_str());
            return self.tell_of_end(&target);
        }
        let info = &mut params["targetInfo"];
        info["browserContextId"] = context.name.as_str().into();
        let target = info["targetId"].as_str().unwrap_or_default().to_owned();
        match context.tabs.iter_mut().find(|tab| tab["targetId"] == target.as_str()) {
            Some(tab) => *tab = info.clone(),
            None => context.tabs.push(info.clone()),
        }
        let is_new = method == "Target.targetCreated";
        // Opened by a page, not by a program.
        let is_window = !info["openerId"].is_null();
        for (connection, discovers, attaches) in self.programs() {
            if discovers {
                self.event(connection, "", method, &params);
            }
            for (session, waits) in attaches.iter().filter(|_| is_new) {
                let _ = self.attach(connection, session, &target, *waits && is_window);
            }
        }
        if is_new && is_window {
            self.call(number, None, "Sanderling.go", json!({ "targetId": target }));
        }
    }

    fn programs(&self) -> Vec<(Connection, bool, HashMap<String, Waits>)> {
        let programs = self.connections.iter();
        programs
            .map(|(number, it)| (*number, it.discovers, it.attaches.clone()))
            .collect()
    }

    fn tell_of_end(&mut self, gone: &str) {
        let left: Vec<_> = (self.sessions.iter())
            .filter(|(_, session)| matches!(session, Session::Tab { target, .. } if target == gone))
            .map(|(name, _)| name.clone())
            .collect();
        for session in left {
            self.detach(&session, true);
        }
        for (connection, discovers, _) in self.programs() {
            if discovers {
                let params = json!({ "targetId": gone });
                self.event(connection, "", "Target.targetDestroyed", &params);
            }
        }
    }

    /// Closes a context, or tidies up after one that has ended by itself.
    fn dispose(&mut self, number: usize) {
        let Some(context) = self.contexts.get_mut(number).and_then(|slot| slot.0.take()) else {
            return;
        };
        for tab in &context.tabs {
            self.tell_of_end(tab["targetId"].as_str().unwrap_or_default());
        }
        context.close();
        let left: Vec<_> =
            self.waiting.extract_if(|_, asker| asker.context == number).map(|(_, it)| it).collect();
        for asker in left {
            self.refuse(&asker);
        }
    }

    fn end(&mut self, number: usize) {
        let is_first = number == FIRST && self.context(FIRST).is_some();
        self.dispose(number);
        if is_first {
            // As when a person closes Chrome.
            eprintln!("sanderling: the browser has ended");
            self.is_over = true;
        }
    }
}
