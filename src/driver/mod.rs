//! Lets programs that test web sites drive the browser: `sanderling --webdriver`, which speaks
//! WebDriver (<https://www.w3.org/TR/webdriver2/>) as Selenium and others do.
//!
//! This process only passes on what it is asked over HTTP. Each session is a browser process of its
//! own with an empty profile that is deleted at the end (`session.rs`), so sessions can run side
//! by side, know nothing of each other or of the person, and a crash ends only one of them. The
//! two talk over standard input and output.
//!
//! Nothing of this runs unless someone starts it with that option. The port can be reached from
//! this computer only, and not by web pages: see `refuse`. Other programs on this computer can
//! reach it, as with the drivers of other browsers. They get a browser without the person's data,
//! and no files unless `--allow-files` was given.

mod protocol;
mod routes;
mod session;
mod tabs;

use std::collections::HashMap;
use std::convert::Infallible;
use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

pub use self::protocol::{PROTOCOL_PORT, TABS_OPTION, serve_protocol};
pub use self::session::run_session;
pub use self::tabs::run_tabs;
pub(crate) use self::tabs::{GivenInput, console_event, dialog_event, encode};

/// Where it listens if nothing else is said, as other drivers do.
pub const PORT: u16 = 4444;
pub const SESSION_OPTION: &str = "--webdriver-session";
/// The longest request, which is a script or text to type.
const LONGEST: usize = 64 * 1024 * 1024;
/// How much of a refused request is read, and for how long, before it is thrown away.
const LONGEST_REFUSED: usize = 64 * 1024;
const REFUSED_LIMIT: Duration = Duration::from_secs(1);
const MOST_SESSIONS: usize = 64;
/// How long a browser gets to close itself.
const CLOSING_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub struct Options {
    pub show: bool,
    pub left_monitor: bool,
    /// Pages from files, and choosing files for pages.
    pub allow_files: bool,
    /// Of sites. WebDriver has a way of its own to ask for this.
    pub ignore_certificates: bool,
}

/// What a session is asked, on a line of its own.
#[derive(Deserialize, Serialize)]
struct Question {
    id: u64,
    method: String,
    path: String,
    body: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct Reply {
    id: u64,
    status: u16,
    body: String,
}

/// One of WebDriver's errors.
fn failure(status: StatusCode, name: &str, message: &str) -> (StatusCode, String) {
    let value = json!({ "error": name, "message": message, "stacktrace": "" });
    (status, json!({ "value": value }).to_string())
}

fn is_gone() -> (StatusCode, String) {
    failure(StatusCode::NOT_FOUND, "invalid session id", "there is no such session, or its browser has ended")
}

pub fn serve(port: u16, options: Options) -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|error| format!("could not listen on port {port}: {error}"))?;
        let port = listener.local_addr()?.port();
        println!("Sanderling listens for WebDriver on http://127.0.0.1:{port}");
        let driver = Arc::new(Driver {
            port,
            options,
            sessions: Mutex::default(),
        });
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(connection) => connection,
                // Such as too many open files, which can get better.
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let driver = driver.clone();
            tokio::spawn(async move {
                let answer = service_fn(move |request| {
                    let driver = driver.clone();
                    async move { Ok::<_, Infallible>(driver.answer(request).await) }
                });
                // Whoever asked has gone away if this fails.
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), answer)
                    .await;
            });
        }
    })
}

struct Driver {
    port: u16,
    options: Options,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

impl Driver {
    async fn answer(self: Arc<Self>, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let (status, body) = match refuse(request.method(), request.headers(), self.port) {
            Some(reason) => {
                // Closing a connection with something left to read can lose the answer.
                let content = Limited::new(request.into_body(), LONGEST_REFUSED).collect();
                let _ = tokio::time::timeout(REFUSED_LIMIT, content).await;
                failure(StatusCode::FORBIDDEN, "unknown error", reason)
            }
            None => self.act(request).await,
        };
        let mut response = Response::new(Full::new(Bytes::from(body)));
        *response.status_mut() = status;
        let headers = response.headers_mut();
        let json = HeaderValue::from_static("application/json; charset=utf-8");
        headers.insert(header::CONTENT_TYPE, json);
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        response
    }

    async fn act(self: Arc<Self>, request: Request<Incoming>) -> (StatusCode, String) {
        let (parts, body) = request.into_parts();
        let path = parts.uri.path().trim_end_matches('/').to_owned();
        let Ok(body) = Limited::new(body, LONGEST).collect().await else {
            return failure(StatusCode::BAD_REQUEST, "invalid argument", "the request is too long or was cut off");
        };
        let Ok(body) = String::from_utf8(body.to_bytes().into()) else {
            return failure(StatusCode::BAD_REQUEST, "invalid argument", "the request is not UTF-8");
        };
        let mut names = path.split('/').skip(1);
        match (parts.method.as_str(), names.next(), names.next(), names.next()) {
            ("GET", Some("status"), None, None) => {
                let is_ready = lock(&self.sessions).len() < MOST_SESSIONS;
                let value = json!({ "ready": is_ready, "message": "", "version": version() });
                (StatusCode::OK, json!({ "value": value }).to_string())
            }
            ("POST", Some("session"), None, None) => self.open(body).await,
            ("DELETE", Some("session"), Some(id), None) => {
                let session = lock(&self.sessions).remove(id);
                let Some(session) = session else {
                    return is_gone();
                };
                session.close().await;
                (StatusCode::OK, json!({ "value": null }).to_string())
            }
            (method, Some("session"), Some(id), Some(_)) => {
                let session = lock(&self.sessions).get(id).cloned();
                match session {
                    Some(session) => session.ask(method, &path, body).await.unwrap_or_else(is_gone),
                    None => is_gone(),
                }
            }
            _ => failure(StatusCode::NOT_FOUND, "unknown command", "Command not found"),
        }
    }

    async fn open(self: Arc<Self>, body: String) -> (StatusCode, String) {
        if lock(&self.sessions).len() >= MOST_SESSIONS {
            return failure(StatusCode::INTERNAL_SERVER_ERROR, "session not created", "there are too many sessions");
        }
        let session = match Session::start(self.options) {
            Ok(session) => session,
            Err(error) => {
                let message = format!("the browser did not start: {error}");
                return failure(StatusCode::INTERNAL_SERVER_ERROR, "session not created", &message);
            }
        };
        let Some(answer) = session.ask("POST", "/session", body).await else {
            return failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session not created",
                "the browser ended while it started",
            );
        };
        let id = serde_json::from_str::<Value>(&answer.1).ok();
        let id = id.as_ref().and_then(|answer| answer["value"]["sessionId"].as_str());
        match id {
            Some(id) => {
                let mut sessions = lock(&self.sessions);
                // Those whose browser has ended by itself.
                sessions.retain(|_, session| !session.has_ended());
                sessions.insert(id.to_owned(), session);
            }
            None => session.close().await,
        }
        answer
    }
}

/// Keeps web pages away. Any page can send requests to this computer, but it cannot keep its browser
/// from saying which site they are from, nor which name led here ("DNS rebinding").
fn refuse(method: &Method, headers: &HeaderMap, port: u16) -> Option<&'static str> {
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return Some("web pages may not drive the browser");
    }
    let host = headers.get(header::HOST).and_then(|host| host.to_str().ok()).unwrap_or_default();
    let is_right = ["localhost", "127.0.0.1"].iter().any(|name| {
        let rest = host.strip_prefix(name);
        rest.is_some_and(|rest| rest == format!(":{port}") || rest.is_empty() && port == 80)
    });
    if !is_right {
        return Some("the address has to be localhost or 127.0.0.1");
    }
    // Pages can send these kinds without asking first.
    let kind = headers.get(header::CONTENT_TYPE).and_then(|kind| kind.to_str().ok());
    let kind = kind.map(|kind| kind.split(';').next().unwrap_or_default().trim().to_lowercase());
    let is_from_form = matches!(
        kind.as_deref(),
        Some("application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
    );
    (*method == Method::POST && is_from_form).then_some("the content has to be JSON")
}

/// A browser that was started for a session.
struct Session {
    child: Mutex<Child>,
    /// None once it should end.
    input: Mutex<Option<ChildStdin>>,
    waiting: Arc<Mutex<Waiting>>,
}

#[derive(Default)]
struct Waiting {
    last: u64,
    /// Who waits for which answer. None once the browser has ended.
    senders: Option<HashMap<u64, oneshot::Sender<Reply>>>,
}

impl Session {
    fn start(options: Options) -> std::io::Result<Arc<Self>> {
        let mut command = Command::new(std::env::current_exe()?);
        command.arg(SESSION_OPTION);
        for (is_wanted, name) in [
            (options.show, "--show"),
            (options.left_monitor, "--left-monitor"),
            (options.allow_files, "--allow-files"),
        ] {
            if is_wanted {
                command.arg(name);
            }
        }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take();
        let output = child.stdout.take();
        let waiting = Arc::new(Mutex::new(Waiting {
            last: 0,
            senders: Some(HashMap::new()),
        }));
        let answered = waiting.clone();
        let session = Arc::new(Self {
            child: Mutex::new(child),
            input: Mutex::new(input),
            waiting,
        });
        std::thread::Builder::new().name("Session".into()).spawn(move || {
            for line in output.into_iter().flat_map(|output| BufReader::new(output).lines()) {
                let Ok(line) = line else { break };
                let Ok(reply) = serde_json::from_str::<Reply>(&line) else { continue };
                let sender = (lock(&answered).senders.as_mut())
                    .and_then(|senders| senders.remove(&reply.id));
                if let Some(sender) = sender {
                    let _ = sender.send(reply);
                }
            }
            // Whoever still waits hears of it.
            lock(&answered).senders = None;
        })?;
        Ok(session)
    }

    /// None if the browser has ended.
    async fn ask(&self, method: &str, path: &str, body: String) -> Option<(StatusCode, String)> {
        let receiver = {
            let mut waiting = lock(&self.waiting);
            waiting.last += 1;
            let id = waiting.last;
            let (sender, receiver) = oneshot::channel();
            waiting.senders.as_mut()?.insert(id, sender);
            let (method, path) = (method.into(), path.into());
            let mut line = serde_json::to_vec(&Question { id, method, path, body }).ok()?;
            line.push(b'\n');
            drop(waiting);
            lock(&self.input).as_mut()?.write_all(&line).ok()?;
            receiver
        };
        let reply = receiver.await.ok()?;
        let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        Some((status, reply.body))
    }

    fn has_ended(&self) -> bool {
        !matches!(lock(&self.child).try_wait(), Ok(None))
    }

    /// Ends the browser, also if it hangs.
    async fn close(&self) {
        lock(&self.input).take();
        let end = Instant::now() + CLOSING_LIMIT;
        while !self.has_ended() {
            if Instant::now() > end {
                let mut child = lock(&self.child);
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// The name of this version, for programs that ask.
fn version() -> &'static str {
    crate::updates::release().unwrap_or(env!("CARGO_PKG_VERSION"))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_pages_are_refused() {
        let refused = |method: Method, headers: &[(&'static str, &str)]| {
            let headers = headers.iter().map(|(name, value)| {
                (header::HeaderName::from_static(name), HeaderValue::from_str(value).unwrap())
            });
            refuse(&method, &headers.collect(), 4444).is_some()
        };
        let host = ("host", "localhost:4444");
        assert!(!refused(Method::GET, &[host]));
        assert!(!refused(Method::POST, &[host]));
        assert!(!refused(Method::POST, &[("host", "127.0.0.1:4444"), ("content-type", "application/json;charset=UTF-8")]));
        // A page, also one of this computer, and one whose name was made to lead here.
        assert!(refused(Method::POST, &[host, ("origin", "https://evil.test")]));
        assert!(refused(Method::POST, &[host, ("origin", "null")]));
        assert!(refused(Method::GET, &[host, ("sec-fetch-site", "cross-site")]));
        assert!(refused(Method::GET, &[("host", "evil.test:4444")]));
        assert!(refused(Method::GET, &[("host", "localhost.evil.test:4444")]));
        assert!(refused(Method::GET, &[("host", "localhost:80")]));
        assert!(refused(Method::GET, &[]));
        assert!(refused(Method::POST, &[host, ("content-type", "text/plain; charset=utf-8")]));
    }
}
